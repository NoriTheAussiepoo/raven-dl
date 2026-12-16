//! Instagram posts and reels, ported from yt-dlp's `extractor/instagram.py`.

use regex::Regex;
use serde_json::{Value, json};

use crate::context::Context;
use crate::error::{Error, Result};
use crate::http::Request;
use crate::info::{Extracted, Format, MediaInfo, Playlist, Thumbnail};
use crate::utils::{decode_base_n, encode_base_n, jarr, jf64, jint, jstr, jstring, ju64, search_json};

const IE: &str = "Instagram";
const ENCODING_CHARS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const WEB_APP_ID: &str = "936619743392459";
const IOS_APP_ID: &str = "124024574287414";
const POST_DOC_ID: &str = "27130156389949648";
/// Raven has no TLS impersonation (yt-dlp uses curl_cffi for this).
const CAN_IMPERSONATE: bool = false;

/// Shortcode in a post/reel/tv URL.
pub fn shortcode(url: &str) -> Option<String> {
    let url = url.trim();
    let url = if url.contains("://") { url.to_owned() } else { format!("https://{url}") };
    let re = Regex::new(r"^https?://(?:www\.)?instagram\.com(?:/([^/?#]+))?/(p|tv|reels?)/([^/?#&]+)").ok()?;
    let c = re.captures(&url)?;
    if c.get(1).is_some_and(|m| m.as_str() == "share") {
        return None;
    }
    if c[2].starts_with("reel") && &c[3] == "audio" {
        return None;
    }
    Some(c[3].to_owned())
}

pub fn suitable(url: &str) -> bool {
    shortcode(url).is_some()
}

fn shortcode_to_pk(code: &str) -> Option<u128> {
    let code = if code.chars().count() > 28 { &code[..code.len() - 28] } else { code };
    decode_base_n(code, ENCODING_CHARS)
}

fn pk_to_shortcode(pk: &Value) -> Option<String> {
    let s = match pk {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let n: u128 = s.split('_').next()?.parse().ok()?;
    Some(encode_base_n(n, ENCODING_CHARS))
}

struct Ig<'a> {
    ctx: &'a Context,
    id: String,
}

impl Ig<'_> {
    fn logged_in(&self) -> bool {
        self.ctx.http.cookie("https://www.instagram.com/", "sessionid").is_some()
    }

    fn app_id(&self) -> &str {
        match self.ctx.opts.extractor_arg_first("instagram", "app_id") {
            Some("ios") => IOS_APP_ID,
            Some("web") | None => WEB_APP_ID,
            Some(other) => other,
        }
    }

    fn api_base(&self) -> &'static str {
        if self.app_id() == WEB_APP_ID { "https://www.instagram.com/api/v1" } else { "https://i.instagram.com/api/v1" }
    }

    fn api_headers(&self) -> Vec<(String, String)> {
        vec![
            ("X-IG-App-ID".into(), self.app_id().to_owned()),
            ("X-ASBD-ID".into(), "359341".into()),
            ("X-IG-WWW-Claim".into(), "0".into()),
            ("Origin".into(), "https://www.instagram.com".into()),
            ("Accept".into(), "*/*".into()),
        ]
    }

    fn is_login_redirect(url: &url::Url) -> bool {
        url.path().starts_with("/accounts/login") || url.path() == "/"
    }

    async fn lsd_token(&self) -> Result<String> {
        self.ctx.to_screen(IE, None, "Setting up session");
        let page = self.ctx.http.get_text("https://www.instagram.com/").await?;
        if let Some(t) = search_json(&page, r#"<script\b[^>]*\bid="__eqmc"[^>]*>"#).and_then(|v| jstring(&v, "/l")) {
            return Ok(t);
        }
        crate::utils::search_regex(&page, r#"\["LSD",\[\],\{"token":"([^"]+)""#)
            .ok_or_else(|| Error::Extractor("Unable to extract Instagram LSD token".into()))
    }

    fn media_formats(&self, media: &Value) -> Vec<Format> {
        let mut formats = Vec::new();
        let vcodec = jstring(media, "/video_codec");
        let acodec = match media.get("has_audio").and_then(Value::as_bool) {
            Some(false) => Some("none".to_owned()),
            _ => None,
        };
        for v in jarr(media, "/video_versions") {
            let Some(url) = jstr(v, "/url") else { continue };
            let id = jstring(v, "/id").or_else(|| jint(v, "/type").map(|t| t.to_string())).unwrap_or_default();
            formats.push(Format {
                format_id: id,
                url: url.to_owned(),
                ext: "mp4".into(),
                width: jint(v, "/width").map(|w| w as u32),
                height: jint(v, "/height").map(|h| h as u32),
                vcodec: vcodec.clone(),
                acodec: acodec.clone(),
                ..Default::default()
            });
        }
        if let Some(mpd) = jstr(media, "/video_dash_manifest") {
            formats.extend(crate::manifest::parse_mpd_formats(mpd, None, "dash"));
        }
        formats
    }

    fn media_info(&self, base: &MediaInfo, media: &Value) -> MediaInfo {
        let mut info = base.clone();
        if let Some(code) = media.get("pk").and_then(pk_to_shortcode) {
            info.id = code;
        }
        info.formats = self.media_formats(media);
        info.duration = jf64(media, "/video_duration");
        let mut thumbs: Vec<Thumbnail> = jarr(media, "/image_versions2/candidates")
            .iter()
            .filter_map(|c| {
                Some(Thumbnail {
                    url: jstring(c, "/url")?,
                    width: jint(c, "/width").map(|w| w as u32),
                    height: jint(c, "/height").map(|h| h as u32),
                    ..Default::default()
                })
            })
            .collect();
        thumbs.reverse();
        for (i, t) in thumbs.iter_mut().enumerate() {
            t.preference = Some(i as i32);
        }
        info.thumbnails = thumbs;
        info
    }

    fn product(&self, product: &Value, url: &str) -> Result<Extracted> {
        let product = match product {
            Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
            other => other.clone(),
        };
        let username = jstring(&product, "/user/username");
        let base = MediaInfo {
            id: product.get("pk").and_then(pk_to_shortcode).unwrap_or_else(|| self.id.clone()),
            title: jstring(&product, "/title")
                .filter(|t| !t.is_empty())
                .or_else(|| username.as_ref().map(|u| format!("Video by {u}")))
                .unwrap_or_else(|| format!("Instagram video {}", self.id)),
            description: jstring(&product, "/caption/text"),
            channel: username.clone(),
            uploader_id: jint(&product, "/user/pk").map(|p| p.to_string()).or_else(|| jstring(&product, "/user/pk")),
            uploader: jstring(&product, "/user/full_name"),
            uploader_url: username.as_ref().map(|u| format!("https://www.instagram.com/{u}/")),
            timestamp: jint(&product, "/taken_at"),
            view_count: ju64(&product, "/view_count"),
            like_count: ju64(&product, "/like_count"),
            comment_count: ju64(&product, "/comment_count"),
            webpage_url: url.to_owned(),
            http_headers: [("Referer".to_owned(), "https://www.instagram.com/".to_owned())].into_iter().collect(),
            ..Default::default()
        };
        if let Some(items) = product.get("carousel_media").and_then(Value::as_array).filter(|a| !a.is_empty()) {
            let entries: Vec<Extracted> = items
                .iter()
                .map(|m| self.media_info(&base, m))
                .filter(|m| !m.formats.is_empty())
                .map(|m| Extracted::Media(Box::new(m)))
                .collect();
            if entries.is_empty() {
                return Err(Error::NoFormats("There is no video in this post".into()));
            }
            return Ok(Extracted::Playlist(Playlist {
                id: base.id.clone(),
                title: username.map(|u| format!("Post by {u}")),
                webpage_url: url.to_owned(),
                description: base.description.clone(),
                entries,
                ..Default::default()
            }));
        }
        let info = self.media_info(&base, &product);
        if info.formats.is_empty() {
            return Err(Error::NoFormats("There is no video in this post".into()));
        }
        Ok(Extracted::Media(Box::new(info)))
    }

    /// The logged-out GraphQL post query (needs browser impersonation to succeed).
    async fn graphql(&self, url: &str, media_id: &str, csrf: Option<&str>) -> Result<Value> {
        let lsd = self.lsd_token().await?;
        self.ctx.to_screen(IE, Some(&self.id), "Downloading post data");
        let mut headers = self.api_headers();
        headers.extend([
            ("X-FB-Friendly-Name".to_owned(), "PolarisLoggedOutDesktopWWWPostRootContentQuery".to_owned()),
            ("X-FB-LSD".to_owned(), lsd.clone()),
            ("X-Requested-With".to_owned(), "XMLHttpRequest".to_owned()),
            ("Referer".to_owned(), url.to_owned()),
        ]);
        if let Some(c) = csrf {
            headers.push(("X-CSRFToken".into(), c.to_owned()));
        }
        let form = vec![
            ("lsd".to_owned(), lsd),
            ("fb_api_caller_class".to_owned(), "RelayModern".to_owned()),
            ("fb_api_req_friendly_name".to_owned(), "PolarisLoggedOutDesktopWWWPostRootContentQuery".to_owned()),
            ("server_timestamps".to_owned(), "true".to_owned()),
            ("variables".to_owned(), json!({"media_id": media_id}).to_string()),
            ("doc_id".to_owned(), POST_DOC_ID.to_owned()),
        ];
        let resp = self
            .ctx
            .http
            .json(&Request::post("https://www.instagram.com/api/graphql").headers(headers).form(form))
            .await
            .unwrap_or_else(|e| {
                self.ctx.debug(&format!("[Instagram] GraphQL request failed: {e}"));
                Value::Null
            });
        if resp.pointer("/data/xig_polaris_media").is_none() {
            let snippet: String = resp.to_string().chars().take(300).collect();
            self.ctx.debug(&format!("[Instagram] GraphQL returned no media: {snippet}"));
        }
        Ok(resp)
    }

    async fn extract(&self, url: &str) -> Result<Extracted> {
        let pk = shortcode_to_pk(&self.id).ok_or_else(|| Error::Extractor(format!("invalid shortcode {}", self.id)))?;
        let media_id = pk.to_string();

        if self.logged_in() {
            self.ctx.to_screen(IE, Some(&self.id), "Downloading video info");
            let req = Request::get(format!("{}/media/{media_id}/info/", self.api_base())).headers(self.api_headers());
            match self.ctx.http.send(&req).await {
                Ok(resp) if !Self::is_login_redirect(resp.url()) => {
                    let v: Value = serde_json::from_str(&resp.text().await?)?;
                    if let Some(item) = v.pointer("/items/0") {
                        return self.product(item, url);
                    }
                }
                Ok(_) | Err(Error::HttpStatus { .. }) => {}
                Err(e) => return Err(e),
            }
            self.ctx.warn("The provided Instagram account cookies are no longer valid");
            self.ctx.http.remove_cookie(".instagram.com", "sessionid");
        }

        self.ctx.to_screen(IE, Some(&self.id), "Checking post accessibility");
        let check = self
            .ctx
            .http
            .json(
                &Request::get(format!("{}/web/get_ruling_for_content/", self.api_base()))
                    .query("content_type", "MEDIA")
                    .query("target_id", &media_id)
                    .headers(self.api_headers()),
            )
            .await
            .unwrap_or_else(|e| {
                self.ctx.debug(&format!("[Instagram] accessibility check request failed: {e}"));
                Value::Null
            });
        let csrf = self.ctx.http.cookie("https://www.instagram.com/", "csrftoken");
        let csrf = match csrf {
            None => {
                self.ctx.warn(&format!("[Instagram] {}: No CSRF token set by Instagram API", self.id));
                None
            }
            Some(c) if jstr(&check, "/status") == Some("ok") => Some(c),
            Some(_) => {
                self.ctx.warn(&format!("[Instagram] {}: Instagram API is not granting access", self.id));
                None
            }
        };

        // Like yt-dlp, only ask the GraphQL API when the TLS fingerprint can be
        // impersonated; otherwise it answers with an error page.
        let resp = if CAN_IMPERSONATE { self.graphql(url, &media_id, csrf.as_deref()).await? } else { Value::Null };
        let mut media = resp.pointer("/data/xig_polaris_media").cloned();
        let mut product =
            media.as_ref().and_then(|m| m.get("if_not_gated_logged_out")).cloned().filter(Value::is_object);

        if product.is_none() {
            let title = jstring(&check, "/title");
            let desc = jstring(&check, "/description");
            let error = crate::utils::join_nonempty([title, desc], ": ").unwrap_or_default();
            if error.contains("Restricted Video") {
                return Err(Error::LoginRequired(format!(
                    "{error}. Use --cookies to pass the cookies of a logged-in account"
                )));
            } else if !error.is_empty() {
                return Err(Error::Extractor(error));
            } else if self.id.chars().count() > 28 {
                return Err(Error::LoginRequired(
                    "This content is only available for registered users who follow this account (use --cookies)"
                        .into(),
                ));
            }
            self.ctx.to_screen(IE, Some(&self.id), "Downloading webpage");
            let (page, final_url) =
                self.ctx.http.text(&Request::get(format!("https://www.instagram.com/p/{}", self.id))).await?;
            if Self::is_login_redirect(&final_url) {
                return Err(Error::LoginRequired(
                    "The webpage request was redirected to the login page. You have exceeded the rate-limit for \
                     accessing posts anonymously; use --cookies"
                        .into(),
                ));
            }
            media = find_polaris_media(&page);
            product = media.as_ref().and_then(|m| m.get("if_not_gated_logged_out")).cloned().filter(Value::is_object);
        }
        let product = product.ok_or_else(|| {
            Error::Extractor(
                "Instagram sent an empty media response. Check if this post is accessible in your browser without \
                 being logged in. If it is not, use --cookies"
                    .into(),
            )
        })?;
        self.product(&product, url)
    }
}

/// Look through `<script data-sjs>` blobs for `xig_polaris_media`.
fn find_polaris_media(page: &str) -> Option<Value> {
    let re = Regex::new(r"<script\b[^>]+\bdata-sjs>(\{.+?\})</script>").ok()?;
    for c in re.captures_iter(page) {
        let Ok(v) = serde_json::from_str::<Value>(&c[1]) else { continue };
        if let Some(found) = find_key(&v, "xig_polaris_media") {
            return Some(found.clone());
        }
    }
    None
}

fn find_key<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(key).filter(|x| x.is_object()) {
                return Some(x);
            }
            m.values().find_map(|x| find_key(x, key))
        }
        Value::Array(a) => a.iter().find_map(|x| find_key(x, key)),
        _ => None,
    }
}

pub async fn extract(ctx: &Context, url: &str) -> Result<Extracted> {
    let id = shortcode(url).ok_or_else(|| Error::UnsupportedUrl(url.to_owned()))?;
    let canonical = format!("https://www.instagram.com/p/{id}/");
    Ig { ctx, id }.extract(&canonical).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(shortcode("https://instagram.com/p/aye83DjauH/?foo=bar#abc").as_deref(), Some("aye83DjauH"));
        assert_eq!(shortcode("https://www.instagram.com/reel/Chunk8-jurw/").as_deref(), Some("Chunk8-jurw"));
        assert_eq!(
            shortcode("https://www.instagram.com/marvelskies.fc/reel/CWqAgUZgCku/").as_deref(),
            Some("CWqAgUZgCku")
        );
        assert!(shortcode("https://www.instagram.com/reels/audio/123/").is_none());
        assert!(shortcode("https://www.instagram.com/share/reel/abc/").is_none());
    }

    #[test]
    fn pk_roundtrip() {
        let pk = shortcode_to_pk("CWqAgUZgCku").unwrap();
        assert_eq!(pk_to_shortcode(&json!(pk.to_string())).unwrap(), "CWqAgUZgCku");
        assert_eq!(pk_to_shortcode(&json!(format!("{pk}_12345"))).unwrap(), "CWqAgUZgCku");
    }
}
