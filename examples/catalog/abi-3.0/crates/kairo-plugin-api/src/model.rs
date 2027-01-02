use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const MAX_MESSAGE: usize = 4 * 1024 * 1024;
pub const MAX_DATA: usize = 4096;
pub type Headers = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub sources: Vec<Source>,
    #[serde(default)]
    pub requires: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Source {
    pub name: String,
    #[serde(default)]
    pub prefixes: Vec<String>,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub playback: Playback,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum Playback {
    #[default]
    Direct,
    Mirror {
        #[serde(default)]
        providers: Vec<String>,
        #[serde(default, rename = "directFallback")]
        direct_fallback: bool,
    },
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub identifier: String,
    pub title: String,
    pub author: String,
    pub length: Option<u64>,
    pub is_stream: bool,
    pub is_seekable: bool,
    pub uri: Option<String>,
    pub artwork_url: Option<String>,
    pub isrc: Option<String>,
    #[serde(default)]
    pub plugin_info: Map<String, Value>,
    pub data: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Load {
    Empty,
    Track(Track),
    Search(Vec<Track>),
    Playlist {
        name: String,
        tracks: Vec<Track>,
        selected: Option<usize>,
        #[serde(default, rename = "pluginInfo")]
        plugin_info: Map<String, Value>,
    },
}

#[derive(Serialize, Deserialize)]
pub struct Media {
    pub url: String,
    #[serde(default)]
    pub headers: Headers,
}

#[derive(Serialize, Deserialize)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub body: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Headers,
    pub body: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Failure {
    Rejected(String),
    Unavailable(String),
}
