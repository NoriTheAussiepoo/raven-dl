//! Site extractors. Each one turns a URL into [`Extracted`] metadata.

pub mod instagram;
pub mod tiktok;
pub mod youtube;

use crate::context::Context;
use crate::error::{Error, Result};
use crate::info::Extracted;

/// The supported sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    YouTube,
    TikTok,
    Instagram,
}

impl Site {
    pub const ALL: [Site; 3] = [Site::YouTube, Site::TikTok, Site::Instagram];

    pub fn name(self) -> &'static str {
        match self {
            Site::YouTube => "youtube",
            Site::TikTok => "TikTok",
            Site::Instagram => "Instagram",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Site::YouTube => "Youtube",
            Site::TikTok => "TikTok",
            Site::Instagram => "Instagram",
        }
    }

    /// Which site handles `url`, if any.
    pub fn for_url(url: &str) -> Option<Site> {
        if youtube::suitable(url) {
            Some(Site::YouTube)
        } else if tiktok::suitable(url) {
            Some(Site::TikTok)
        } else if instagram::suitable(url) {
            Some(Site::Instagram)
        } else {
            None
        }
    }
}

/// Extract `url` with whichever extractor accepts it.
pub async fn extract(ctx: &Context, url: &str) -> Result<Extracted> {
    let url = url.trim();
    let site = Site::for_url(url).ok_or_else(|| Error::UnsupportedUrl(url.to_owned()))?;
    let mut result = match site {
        Site::YouTube => youtube::extract(ctx, url).await?,
        Site::TikTok => tiktok::extract(ctx, url).await?,
        Site::Instagram => instagram::extract(ctx, url).await?,
    };
    stamp(&mut result, site, url);
    Ok(result)
}

fn stamp(e: &mut Extracted, site: Site, url: &str) {
    match e {
        Extracted::Media(m) => {
            m.extractor = site.name().to_owned();
            m.extractor_key = site.key().to_owned();
            m.original_url.get_or_insert_with(|| url.to_owned());
            m.finalize();
        }
        Extracted::Playlist(p) => {
            p.extractor = site.name().to_owned();
            let total = p.entries.len();
            let (pid, ptitle) = (p.id.clone(), p.title.clone());
            for (i, entry) in p.entries.iter_mut().enumerate() {
                stamp(entry, site, url);
                if let Extracted::Media(m) = entry {
                    m.playlist_index = Some(i + 1);
                    m.n_entries = Some(total);
                    m.playlist_id = Some(pid.clone());
                    m.playlist = ptitle.clone().or_else(|| Some(pid.clone()));
                }
            }
        }
        Extracted::Url { .. } => {}
    }
}
