//! The mirror and offline imports speak the same Danbooru wire format.
use std::{collections::BTreeMap, path::Path};

use anyhow::Result;
use serde::Deserialize;

use crate::{
    index::Index,
    model::{Harvest, Kin, PostRecord, Rating, Tag, TagHint, TagKind, narrow_post_id},
};

/// Validate a whole page before opening the index. Like a foreground warm,
/// an import updates posts and family facts but never moves the crawl cursor.
pub fn ingest(path: &Path, posts: Vec<DanbooruPost>) -> Result<()> {
    let harvest = posts
        .into_iter()
        .map(Harvest::try_from)
        .collect::<Result<Vec<_>>>()?;
    Index::forge(path)?.absorb_harvest(&harvest)
}

/// A post as returned by the Danbooru posts API.
#[derive(Debug, Deserialize)]
pub struct DanbooruPost {
    id: u64,
    #[serde(default)]
    parent_id: Option<u64>,
    #[serde(default)]
    has_children: bool,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    score: i32,
    #[serde(default)]
    fav_count: u32,
    #[serde(default)]
    image_width: u32,
    #[serde(default)]
    image_height: u32,
    #[serde(default)]
    rating: String,
    #[serde(default)]
    file_ext: String,
    #[serde(default)]
    tag_string: String,
    #[serde(default)]
    tag_string_general: String,
    #[serde(default)]
    tag_string_artist: String,
    #[serde(default)]
    tag_string_copyright: String,
    #[serde(default)]
    tag_string_character: String,
    #[serde(default)]
    tag_string_meta: String,
    #[serde(default)]
    preview_file_url: Option<String>,
    #[serde(default)]
    large_file_url: Option<String>,
    #[serde(default)]
    file_url: Option<String>,
    #[serde(default)]
    media_asset: Option<DanbooruMediaAsset>,
}

impl DanbooruPost {
    /// The exact compare-and-set value for a tag edit, before normalization.
    pub fn tag_string(&self) -> &str {
        &self.tag_string
    }
}

#[derive(Debug, Deserialize)]
struct DanbooruMediaAsset {
    #[serde(default)]
    variants: Vec<DanbooruVariant>,
}

#[derive(Debug, Deserialize)]
struct DanbooruVariant {
    #[serde(rename = "type")]
    kind: String,
    url: String,
}

impl TryFrom<DanbooruPost> for Harvest {
    type Error = anyhow::Error;

    fn try_from(post: DanbooruPost) -> Result<Self> {
        let (tags, tag_hints) = tag_inventory(&post);
        let variants = Variants::from(post.media_asset);
        let flash = post.file_ext.eq_ignore_ascii_case("swf");
        let (preview_url, thumb_360_url, thumb_720_url, large_url, file_url) = if flash {
            (None, None, None, None, None)
        } else {
            (
                post.preview_file_url.or(variants.thumb_180),
                variants.thumb_360,
                variants.thumb_720,
                post.large_file_url,
                post.file_url,
            )
        };
        let id = narrow_post_id(post.id)?;
        let parent = post.parent_id.map(narrow_post_id).transpose()?;
        let has_children = post.has_children;
        let post = PostRecord {
            id,
            rating: Rating::parse(&post.rating),
            score: post.score,
            favs: post.fav_count,
            width: post.image_width,
            height: post.image_height,
            created_at: post.created_at,
            tags,
            tag_hints,
            preview_url,
            thumb_360_url,
            thumb_720_url,
            large_url,
            file_url,
        };
        Ok(Self {
            post,
            kin: Kin {
                id,
                parent,
                has_children,
            },
        })
    }
}

fn tag_inventory(post: &DanbooruPost) -> (Vec<Tag>, Vec<TagHint>) {
    let mut hints = BTreeMap::new();
    for (kind, lane) in [
        (TagKind::General, post.tag_string_general.as_str()),
        (TagKind::Artist, post.tag_string_artist.as_str()),
        (TagKind::Copyright, post.tag_string_copyright.as_str()),
        (TagKind::Character, post.tag_string_character.as_str()),
        (TagKind::Meta, post.tag_string_meta.as_str()),
    ] {
        for tag in lane.split_whitespace().filter_map(Tag::forge) {
            let _old = hints.insert(tag, kind);
        }
    }
    for tag in post.tag_string.split_whitespace().filter_map(Tag::forge) {
        let _kind = hints.entry(tag).or_insert(TagKind::General);
    }
    hints
        .into_iter()
        .map(|(tag, kind)| (tag.clone(), TagHint::new(tag, kind)))
        .unzip()
}

#[derive(Default)]
struct Variants {
    thumb_180: Option<String>,
    thumb_360: Option<String>,
    thumb_720: Option<String>,
}

impl From<Option<DanbooruMediaAsset>> for Variants {
    fn from(asset: Option<DanbooruMediaAsset>) -> Self {
        let mut out = Self::default();
        let Some(asset) = asset else {
            return out;
        };
        for variant in asset.variants {
            match variant.kind.as_str() {
                "180x180" => out.thumb_180 = Some(variant.url),
                "360x360" => out.thumb_360 = Some(variant.url),
                "720x720" => out.thumb_720 = Some(variant.url),
                _ => {}
            }
        }
        out
    }
}
