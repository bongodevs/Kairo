use kairo_core::track::{Playlist, Track};
use serde_json::{Map, Value};

use crate::common::playlist_with_meta;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SearchType {
    Track = 1 << 0,
    Album = 1 << 1,
    Artist = 1 << 2,
    Playlist = 1 << 3,
    Text = 1 << 4,
}

impl SearchType {
    fn from_name(name: &str) -> Option<Self> {
        match name.trim() {
            "track" => Some(Self::Track),
            "album" => Some(Self::Album),
            "artist" => Some(Self::Artist),
            "playlist" => Some(Self::Playlist),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

/// Bitset of requested search result categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchTypes(u8);

impl SearchTypes {
    pub const ALL: Self = Self(
        SearchType::Track as u8
            | SearchType::Album as u8
            | SearchType::Artist as u8
            | SearchType::Playlist as u8
            | SearchType::Text as u8,
    );

    #[must_use]
    pub fn from_csv(raw: Option<&str>) -> Self {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::ALL;
        };
        let mut mask = 0u8;
        for part in raw.split(',') {
            if let Some(kind) = SearchType::from_name(part) {
                mask |= kind as u8;
            }
        }
        if mask == 0 { Self::ALL } else { Self(mask) }
    }

    #[must_use]
    pub const fn contains(self, kind: SearchType) -> bool {
        (self.0 & (kind as u8)) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchText {
    pub text: String,
    pub plugin: Map<String, Value>,
}

impl SearchText {
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), plugin: Map::new() }
    }
}

/// Categorized search results returned by `/v4/loadsearch`.
#[derive(Debug, Default)]
pub struct AudioSearchResult {
    pub tracks: Vec<Track>,
    pub albums: Vec<Playlist>,
    pub artists: Vec<Playlist>,
    pub playlists: Vec<Playlist>,
    pub texts: Vec<SearchText>,
    pub plugin: Map<String, Value>,
}

impl AudioSearchResult {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
            && self.albums.is_empty()
            && self.artists.is_empty()
            && self.playlists.is_empty()
            && self.texts.is_empty()
    }

    #[must_use]
    pub fn filter_types(mut self, types: SearchTypes) -> Self {
        if !types.contains(SearchType::Track) {
            self.tracks.clear();
        }
        if !types.contains(SearchType::Album) {
            self.albums.clear();
        }
        if !types.contains(SearchType::Artist) {
            self.artists.clear();
        }
        if !types.contains(SearchType::Playlist) {
            self.playlists.clear();
        }
        if !types.contains(SearchType::Text) {
            self.texts.clear();
        }
        self
    }
}

pub(crate) fn collection_stub(
    kind: &str,
    name: String,
    url: String,
    artwork_url: Option<String>,
    author: Option<String>,
    total_tracks: Option<u64>,
) -> Playlist {
    playlist_with_meta(kind, name, Vec::new(), url, artwork_url, author, total_tracks)
}
