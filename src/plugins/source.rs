use super::runtime::Runtime;
use kairo_core::{
    ExceptionSeverity, Millis, SourceReference,
    track::{Playlist, SourceData, Track, TrackBuilder, TrackInfo},
};
use kairo_plugin_api::{self as api, Failure, Load, Playback, Source};
use kairo_sources::{
    AudioSource, LoadOutcome, SourceContext,
    migrated::{JIOSAAVN, matches_jiosaavn},
};
use reqwest::{
    Url,
    header::{HeaderName, HeaderValue},
};
use songbird::input::Input;
use std::sync::Arc;

pub(super) struct Adapter {
    pub source: Source,
    pub original: Option<Arc<dyn AudioSource>>,
    pub runtime: Arc<Runtime>,
}

pub(super) fn matches_host(host: &str, claim: &str) -> bool {
    host == claim || host.strip_suffix(claim).is_some_and(|prefix| prefix.ends_with('.'))
}

#[async_trait::async_trait]
impl AudioSource for Adapter {
    fn name(&self) -> &str {
        &self.source.name
    }

    fn can_handle(&self, id: &str) -> bool {
        if self.name() == JIOSAAVN {
            return matches_jiosaavn(id);
        }
        if let Some(original) = &self.original {
            return original.can_handle(id);
        }
        if self.source.prefixes.iter().any(|prefix| id.starts_with(prefix)) {
            return true;
        }
        !self.source.hosts.is_empty()
            && Url::parse(id).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some_and(|host| {
                        self.source.hosts.iter().any(|claim| matches_host(host, claim))
                    })
            })
    }

    fn mirror_providers(&self) -> Option<&[String]> {
        match &self.source.playback {
            Playback::Direct => None,
            Playback::Mirror { providers, .. } => Some(providers),
        }
    }
    fn direct_fallback(&self) -> bool {
        matches!(self.source.playback, Playback::Mirror { direct_fallback: true, .. })
    }

    async fn load(&self, id: &str, _: &SourceContext) -> LoadOutcome {
        let result = self
            .runtime
            .call(async |plugin| {
                let load = plugin.load(self.name(), id).await?;
                convert(self.name(), load, self.original.is_some() || self.name() == JIOSAAVN)
                    .map_err(Failure::Unavailable)
            })
            .await;
        result.unwrap_or_else(|e| {
            let (message, severity) = match e {
                Failure::Rejected(s) => (s, ExceptionSeverity::Common),
                Failure::Unavailable(s) => (s, ExceptionSeverity::Fault),
            };
            LoadOutcome::Error { message, severity, cause: "plugin load".into() }
        })
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let wire = to_wire(track)?;
        let media = self
            .runtime
            .call(async move |plugin| {
                let media = plugin.open(self.name(), wire).await?;
                validate(ctx, &media).map_err(Failure::Unavailable)?;
                Ok(media)
            })
            .await
            .map_err(|e| match e {
                Failure::Rejected(s) | Failure::Unavailable(s) => s,
            })?;
        Ok(ctx.http_input_with_headers(&media.url, media.headers))
    }
}

fn validate(ctx: &SourceContext, media: &api::Media) -> Result<(), String> {
    let url = Url::parse(&media.url).map_err(|e| e.to_string())?;
    ctx.http().validate_url(&url).map_err(|e| e.to_string())?;
    validate_headers(&media.headers)
}

pub(super) fn validate_headers(headers: &api::Headers) -> Result<(), String> {
    for (name, value) in headers {
        let key = HeaderName::from_bytes(name.as_bytes()).map_err(|e| e.to_string())?;
        if matches!(
            key.as_str(),
            "host"
                | "content-length"
                | "connection"
                | "transfer-encoding"
                | "range"
                | "proxy-authorization"
        ) || HeaderValue::from_str(value).is_err()
        {
            return Err("invalid media header".into());
        }
    }
    Ok(())
}

fn convert(source: &str, load: Load, replacement: bool) -> Result<LoadOutcome, String> {
    let build = |t: api::Track| {
        if t.identifier.is_empty() || t.data.as_ref().is_some_and(|d| d.len() > api::MAX_DATA) {
            return Err("invalid plugin track".to_owned());
        }
        if replacement && t.data.is_some() {
            return Err("replacement tracks cannot carry private source data".into());
        }
        let reference = SourceReference::with_title(t.identifier.clone(), t.title.clone());
        let info = TrackInfo {
            source_name: source.into(),
            identifier: t.identifier,
            title: t.title,
            author: t.author,
            length: t.length.map(Millis::new),
            is_stream: t.is_stream,
            is_seekable: t.is_seekable,
            uri: t.uri,
            artwork_url: t.artwork_url,
            isrc: t.isrc,
        };
        let payload =
            t.data.map_or(SourceData::None, |s| SourceData::Opaque(s.into_bytes().into()));
        let track = TrackBuilder::new(reference, info)
            .plugin_info(t.plugin_info)
            .source_data(payload)
            .build();
        if replacement {
            use kairo_core::track::codec::{ExtendedTrackCodec, SourcePayloadCodec};
            ExtendedTrackCodec
                .encode(track.source_data(), track.plugin_info())
                .map_err(|e| e.to_string())?;
        }
        Ok(track)
    };
    Ok(match load {
        Load::Empty => LoadOutcome::Empty,
        Load::Track(track) => LoadOutcome::Track(build(track)?),
        Load::Search(tracks) => {
            LoadOutcome::Search(tracks.into_iter().map(build).collect::<Result<_, _>>()?)
        }
        Load::Playlist { name, tracks, selected, plugin_info } => {
            let tracks = tracks.into_iter().map(build).collect::<Result<_, _>>()?;
            let mut playlist = Playlist::new(name, tracks).with_plugin_info(plugin_info);
            if let Some(i) = selected {
                playlist = playlist.with_selected_track(i).map_err(|e| e.to_string())?
            }
            LoadOutcome::Playlist(playlist)
        }
    })
}

fn to_wire(track: &Track) -> Result<api::Track, String> {
    let t = track.info().ok_or("unresolved plugin track")?;
    let data = match track.source_data() {
        SourceData::None => None,
        SourceData::Opaque(bytes) if bytes.len() <= api::MAX_DATA => {
            Some(std::str::from_utf8(bytes).map_err(|e| e.to_string())?.to_owned())
        }
        _ => return Err("invalid source payload".into()),
    };
    Ok(api::Track {
        identifier: t.identifier.clone(),
        title: t.title.clone(),
        author: t.author.clone(),
        length: t.length.map(Millis::get),
        is_stream: t.is_stream,
        is_seekable: t.is_seekable,
        uri: t.uri.clone(),
        artwork_url: t.artwork_url.clone(),
        isrc: t.isrc.clone(),
        plugin_info: track.plugin_info().clone(),
        data,
    })
}

#[test]
fn replacement_rejects_private_data() {
    let track =
        api::Track { identifier: "id".into(), data: Some("private".into()), ..Default::default() };
    assert!(convert("jiosaavn", Load::Track(track), true).is_err());
}
