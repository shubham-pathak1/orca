//! Metadata contracts contain owned data, never widgets or database handles.
pub use orca_core::library::AdvancedMetadata;
use serde::{Deserialize, Serialize};
use std::hash::{DefaultHasher, Hash, Hasher};

impl MetadataFields {
    pub(crate) fn lyrics_fingerprint(&self) -> String {
        let mut hash = DefaultHasher::new();
        self.lyrics
            .as_deref()
            .unwrap_or_default()
            .trim()
            .hash(&mut hash);
        format!("{:016x}", hash.finish())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetadataFields {
    #[serde(default)]
    pub advanced: Option<AdvancedMetadata>,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub year: Option<i32>,
    pub track_number: Option<i32>,
    pub disc_number: Option<i32>,
    pub genre: Option<String>,
    pub lyrics: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetadataDocument {
    #[serde(flatten)]
    pub fields: MetadataFields,
    pub artwork: Option<String>,
    #[serde(default)]
    pub file_version: String,
    #[serde(default)]
    pub lyrics_fingerprint: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetadataEdit {
    #[serde(flatten)]
    pub fields: MetadataFields,
    pub cover_to_embed: Option<String>,
    #[serde(default)]
    pub remove_cover: bool,
    pub file_version: Option<String>,
    #[serde(default)]
    pub lyrics_fingerprint: String,
}
impl MetadataEdit {
    pub fn lyrics_changed(&self) -> bool {
        self.fields.lyrics_fingerprint() != self.lyrics_fingerprint
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataAssetKind {
    Cover,
    Lyrics,
}
#[derive(Clone, Debug)]
pub enum MetadataRequest {
    Load {
        path: String,
        fetch_cover: bool,
        generation: i32,
    },
    Save {
        edit: Box<MetadataEdit>,
        generation: i32,
    },
    SelectAsset {
        kind: MetadataAssetKind,
        target: String,
        file: String,
        generation: i32,
        revision: i32,
    },
}
impl MetadataRequest {
    pub fn generation(&self) -> i32 {
        match self {
            Self::Load { generation, .. }
            | Self::Save { generation, .. }
            | Self::SelectAsset { generation, .. } => *generation,
        }
    }
}
