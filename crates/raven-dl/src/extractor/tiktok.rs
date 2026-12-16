//! TikTok videos (web page extraction), ported from yt-dlp's `extractor/tiktok.py`.

use base64::Engine;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::context::Context;
use crate::error::{Error, Result};
use crate::http::Request;
use crate::info::{Extracted, Format, MediaInfo, Thumbnail};
use crate::utils::{jarr, jint, jstr, jstring, ju64, parse_qs, proto_relative, qs_first, search_json, truncate};

const IE: &str = "TikTok";
const QUALITIES: &[&str] = &["360p", "540p", "720p", "1080p"];

fn video_re() -> Regex {
    Regex::new(r"^https?://www\.tiktokv?\.com/(?:embed|(?:share|@(?P<user>[\w.-]+)?)/video)/(?P<id>\d+)")
        .expect("valid regex")
}

fn short_re() -> Regex {
    Regex::new(r"^https?://(?:(?:vm|vt)\.tiktok\.com|(?:www\.)tiktok\.com/t)/(?P<id>\w+)").expect("valid regex")
}

fn normalize(url: &str) -> String {
    let url = url.trim();
    if url.contains("://") { url.to_owned() } else { format!("https://{url}") }
}

pub fn suitable(url: &str) -> bool {
    let u = normalize(url);
    let u = u.replacen("://tiktok.com", "://www.tiktok.com", 1);
    video_re().is_match(&u) || short_re().is_match(&u)
}

/// Random header names/values, like yt-dlp's `_generate_blockbuster_headers`, to dodge 403s.
fn blockbuster_headers() -> Vec<(String, String)> {
    const CONSONANTS: &str = "bcdfghjklmnpqrstvwxz";
    let n = crate::utils::random_range(2, 8);
    (0..n)
        .map(|_| {
            let k = crate::utils::random_string(CONSONANTS, crate::utils::random_range(8, 24));
            let v = crate::utils::random_string(CONSONANTS, crate::utils::random_range(16, 32));
            (k, v)
        })
        .collect()
}

/// Attribute `attr` of the first element whose `id` is `id`.
fn element_attr(html: &str, id: &str, attr: &str) -> Option<String> {
    let tag_re = Regex::new(&format!(r#"<[\w:.-]+\s[^>]*\bid\s*=\s*["']{}["'][^>]*>"#, regex::escape(id))).ok()?;
    let tag = tag_re.find(html)?.as_str();
    let attr_re = Regex::new(&format!(r#"\b{}\s*=\s*["']([^"']*)["']"#, regex::escape(attr))).ok()?;
    attr_re.captures(tag).map(|c| crate::utils::unescape_html(&c[1]))
}

/// Solve TikTok's proof-of-work page and set the cookies it asks for.
fn solve_challenge(ctx: &Context, page: &str) -> Result<Vec<String>> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let data = element_attr(page, "cs", "class")
        .and_then(|c| {
            // The value is unpadded base64.
            let padded = format!("{c}{}", "=".repeat((4 - c.len() % 4) % 4));
            b64.decode(padded).ok()
        })
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let Some(mut data) = data else {
        if page.contains("Please wait...") {
            return Err(Error::Extractor("Unable to extract TikTok challenge data".into()));
        }
        return Err(Error::Extractor("Unexpected response from TikTok webpage request".into()));
    };
    ctx.to_screen(IE, None, "Solving JS challenge using native Rust implementation");
    let expected = jstr(&data, "/v/c")
        .and_then(|c| b64.decode(c).ok())
        .ok_or_else(|| Error::extractor("challenge expected digest missing"))?;
    let base = jstr(&data, "/v/a")
        .and_then(|a| b64.decode(a).ok())
        .ok_or_else(|| Error::extractor("challenge base missing"))?;
    let mut base_hash = Sha256::new();
    base_hash.update(&base);
    let mut answer = None;
    for i in 0..=1_000_000u32 {
        let mut h = base_hash.clone();
        h.update(i.to_string().as_bytes());
        if h.finalize().as_slice() == expected.as_slice() {
            answer = Some(i);
            break;
        }
    }
    let answer = answer.ok_or_else(|| Error::extractor("Unable to solve TikTok JS challenge"))?;
    data["d"] = Value::String(b64.encode(answer.to_string()));
    let cookie_value = b64.encode(serde_json::to_string(&data)?);
    let wci = element_attr(page, "wci", "class").ok_or_else(|| Error::extractor("challenge cookie name missing"))?;
    ctx.http.set_cookie(".tiktok.com", &wci, &cookie_value);
    let mut names = vec![wci];
    if let (Some(rci), Some(rs)) = (element_attr(page, "rci", "class"), element_attr(page, "rs", "class")) {
        ctx.http.set_cookie(".tiktok.com", &rci, &rs);
        names.push(rci);
    }
    Ok(names)
}

fn universal_data(page: &str) -> Option<Value> {
    let v = search_json(page, r#"<script[^>]+\bid="__UNIVERSAL_DATA_FOR_REHYDRATION__"[^>]*>"#)?;
    v.get("__DEFAULT_SCOPE__").cloned().filter(Value::is_object)
}

async fn get_page(ctx: &Context, url: &str, id: &str, note: &str) -> Result<String> {
    ctx.to_screen(IE, Some(id), note);
    let req = Request::get(url).headers(blockbuster_headers());
    let (page, final_url) = ctx.http.text(&req).await?;
    if final_url.path() == "/login" {
        return Err(Error::LoginRequired(
            "TikTok is requiring login for access to this content. Use --cookies to pass the cookies of a logged-in account"
                .into(),
        ));
    }
    Ok(page)
}

/// `v..._bytevc1_720p_1234` → (format info, "720p").
fn parse_url_key(key: &str) -> Option<(String, String, String, Option<f64>)> {
    let re = Regex::new(r"v[^_]+_(?P<id>(?P<codec>[^_]+)_(?P<res>\d+p)_(?P<bitrate>\d+))").ok()?;
    let c = re.captures(key)?;
    let codec = if &c["codec"] == "bytevc1" { "h265".to_owned() } else { c["codec"].to_owned() };
    Some((c["id"].to_owned(), codec, c["res"].to_owned(), c["bitrate"].parse::<f64>().ok().map(|b| b / 1000.0)))
}

fn web_formats(item: &Value) -> Vec<Format> {
    let video = item.get("video").cloned().unwrap_or(Value::Null);
    let play_w = jint(&video, "/width").map(|w| w as u32);
    let play_h = jint(&video, "/height").map(|h| h as u32);
    let ratio = match (play_w, play_h) {
        (Some(w), Some(h)) if h > 0 => f64::from(w) / f64::from(h),
        _ => 0.5625,
    };
    let base = |id: &str, url: &str| Format {
        format_id: id.to_owned(),
        url: proto_relative(url),
        ext: "mp4".into(),
        vcodec: Some("h264".into()),
        acodec: Some("aac".into()),
        ..Default::default()
    };
    let mut formats: Vec<Format> = Vec::new();
    for br in jarr(&video, "/bitrateInfo") {
        let urls = jarr(br, "/PlayAddr/UrlList");
        if urls.is_empty() {
            continue;
        }
        let key = jstr(br, "/PlayAddr/UrlKey").unwrap_or("");
        let parsed = parse_url_key(key);
        let (fid, codec, res, tbr) = match &parsed {
            Some((f, c, r, t)) => (f.clone(), Some(c.clone()), Some(r.clone()), *t),
            None => (String::new(), None, None, None),
        };
        let is_bytevc2 = codec.as_deref() == Some("bytevc2");
        let (mut width, mut height) = (None, None);
        if let Some(dim) = res.as_deref().and_then(|r| r.trim_end_matches('p').parse::<u32>().ok()) {
            let dim = if dim == 540 { 576 } else { dim };
            if ratio < 1.0 {
                let y = (f64::from(dim) / ratio) as u32;
                width = Some(dim);
                height = Some(y - y % 2);
            } else {
                let x = (f64::from(dim) * ratio) as u32;
                width = Some(x + x % 2);
                height = Some(dim);
            }
        }
        for u in urls.iter().filter_map(Value::as_str) {
            let mut f = base(&fid, u);
            if let Some(c) = &codec {
                f.vcodec = Some(c.clone());
            }
            f.tbr = tbr;
            f.quality = res.as_deref().and_then(|r| QUALITIES.iter().position(|q| *q == r)).map(|p| p as f64);
            f.width = width;
            f.height = height;
            f.filesize = ju64(br, "/PlayAddr/DataSize");
            f.preference = Some(if is_bytevc2 { -100 } else { -1 });
            if is_bytevc2 {
                f.format_note = Some("UNPLAYABLE".into());
            }
            if url::Url::parse(&f.url).is_ok_and(|p| p.path().ends_with("/media-video-hvc1/")) {
                f.acodec = Some("none".into());
            }
            formats.push(f);
        }
    }
    let play_quality = formats.iter().find(|f| f.width == play_w).and_then(|f| f.quality);
    let mut play_urls: Vec<String> = Vec::new();
    match video.get("playAddr") {
        Some(Value::String(s)) => play_urls.push(s.clone()),
        Some(Value::Array(a)) => play_urls.extend(a.iter().filter_map(|x| jstring(x, "/src"))),
        _ => {}
    }
    for u in play_urls {
        let mut f = base("play", &u);
        f.width = play_w;
        f.height = play_h;
        f.quality = play_quality;
        formats.push(f);
    }
    for u in [jstr(&video, "/downloadAddr"), jstr(&video, "/download/url")].into_iter().flatten() {
        let mut f = base("download", u);
        f.format_note = Some("watermarked".into());
        f.preference = Some(-2);
        formats.push(f);
    }
    // De-duplicate by URL.
    let mut seen = std::collections::HashSet::new();
    formats.retain(|f| !f.url.is_empty() && seen.insert(f.url.clone()));
    if let Some(audio) = jstr(item, "/music/playUrl") {
        let ext = qs_first(&parse_qs(audio), "mime_type")
            .and_then(|m| crate::utils::mimetype2ext(&m.replace('_', "/")))
            .unwrap_or_else(|| "m4a".into());
        formats.push(Format {
            format_id: "audio".into(),
            url: proto_relative(audio),
            acodec: Some(if ext == "m4a" { "aac".into() } else { ext.clone() }),
            ext,
            vcodec: Some("none".into()),
            ..Default::default()
        });
    }
    formats.retain(|f| url::Url::parse(&f.url).map(|u| u.host_str() != Some("www.tiktok.com")).unwrap_or(false));
    formats
}

fn media_from_item(item: &Value, page_url: &str, id: &str) -> MediaInfo {
    let author = item.get("author").cloned().unwrap_or(Value::Null);
    let uploader = jstring(&author, "/uniqueId").or_else(|| jstring(item, "/author/uniqueId"));
    let channel_id = jstring(&author, "/secUid");
    let desc = jstring(item, "/desc");
    let mut thumbs = Vec::new();
    for cid in ["thumbnail", "cover", "dynamicCover", "originCover"] {
        for ptr in [format!("/{cid}"), format!("/video/{cid}")] {
            if let Some(u) = jstr(item, &ptr).filter(|u| u.starts_with("http") || u.starts_with("//")) {
                thumbs.push(Thumbnail {
                    url: proto_relative(u),
                    id: Some(cid.into()),
                    preference: Some(if cid == "dynamicCover" { -2 } else { -1 }),
                    ..Default::default()
                });
            }
        }
    }
    let artists = jstring(item, "/music/authorName");
    MediaInfo {
        id: id.to_owned(),
        title: desc
            .as_deref()
            .map(|d| truncate(d, 72))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("TikTok video #{id}")),
        description: desc,
        webpage_url: page_url.to_owned(),
        uploader: uploader.clone(),
        uploader_id: jstring(&author, "/id"),
        uploader_url: uploader.as_ref().map(|u| format!("https://www.tiktok.com/@{u}")),
        channel: jstring(&author, "/nickname"),
        channel_url: channel_id.as_ref().map(|c| format!("https://www.tiktok.com/@{c}")),
        channel_id,
        duration: jint(item, "/video/duration")
            .filter(|d| *d > 0)
            .or_else(|| jint(item, "/music/duration"))
            .map(|d| d as f64),
        timestamp: jint(item, "/createTime"),
        view_count: ju64(item, "/stats/playCount"),
        like_count: ju64(item, "/stats/diggCount"),
        repost_count: ju64(item, "/stats/shareCount"),
        comment_count: ju64(item, "/stats/commentCount"),
        track: jstring(item, "/music/title"),
        album: jstring(item, "/music/album").filter(|a| !a.is_empty()),
        artist: artists,
        thumbnails: thumbs,
        formats: web_formats(item),
        http_headers: [("Referer".to_owned(), page_url.to_owned())].into_iter().collect(),
        ..Default::default()
    }
}

pub async fn extract(ctx: &Context, url: &str) -> Result<Extracted> {
    let url = normalize(url).replacen("://tiktok.com", "://www.tiktok.com", 1);
    if short_re().is_match(&url) {
        let id = short_re().captures(&url).map(|c| c["id"].to_owned()).unwrap_or_default();
        ctx.to_screen("vm.tiktok", Some(&id), "Resolving short link");
        let resp = ctx.http.send(&Request::get(&url)).await?;
        let target = resp.url().to_string();
        if !video_re().is_match(&target) {
            return Err(Error::Extractor(format!("TikTok short link did not lead to a video: {target}")));
        }
        return Ok(Extracted::Url { url: target });
    }
    let caps = video_re().captures(&url).ok_or_else(|| Error::UnsupportedUrl(url.clone()))?;
    let id = caps["id"].to_owned();
    let user = caps.name("user").map(|m| m.as_str().to_owned());
    let page_url = format!("https://www.tiktok.com/@{}/video/{id}", user.as_deref().unwrap_or("_"));

    let mut page = get_page(ctx, &page_url, &id, "Downloading webpage").await?;
    let mut data = universal_data(&page);
    if data.is_none() {
        let names = solve_challenge(ctx, &page)?;
        page = get_page(ctx, &page_url, &id, "Downloading webpage with challenge cookie").await?;
        for n in names {
            ctx.http.remove_cookie(".tiktok.com", &n);
        }
        data = universal_data(&page);
    }
    let data = data.ok_or_else(|| Error::Extractor("Unable to extract universal data for rehydration".into()))?;
    let detail = data.get("webapp.video-detail").cloned().unwrap_or(Value::Null);
    let status = jint(&detail, "/statusCode").unwrap_or(0);
    let item = detail.pointer("/itemInfo/itemStruct").cloned().unwrap_or(Value::Null);
    if item.get("video").is_none() && item.get("isContentClassified").and_then(Value::as_bool) == Some(true) {
        return Err(Error::LoginRequired(
            "This post may not be comfortable for some audiences. Log in for access (use --cookies)".into(),
        ));
    }
    match status {
        0 if item.is_object() => {}
        10216 | 10222 => {
            return Err(Error::LoginRequired(
                "You do not have permission to view this post. Log into an account that has access (use --cookies)"
                    .into(),
            ));
        }
        10204 => return Err(Error::Extractor("Your IP address is blocked from accessing this post".into())),
        s => return Err(Error::Extractor(format!("{id}: Video not available, status code {s}"))),
    }
    let info = media_from_item(&item, &page_url, &id);
    if info.formats.is_empty() {
        return Err(Error::NoFormats(format!("{id}: No video formats found (this may be a photo post)")));
    }
    Ok(Extracted::Media(Box::new(info)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(suitable("https://www.tiktok.com/@scout2015/video/6718335390845095173"));
        assert!(suitable("https://www.tiktok.com/embed/6718335390845095173"));
        assert!(suitable("https://vm.tiktok.com/ZTRC5xgJp/"));
        assert!(suitable("https://www.tiktok.com/t/ZTRC5xgJp"));
        assert!(!suitable("https://www.tiktok.com/@scout2015"));
    }

    #[test]
    fn url_key() {
        let (id, codec, res, tbr) = parse_url_key("v12044gd0000cie9ce3c77u7dbm2v1sg_bytevc1_720p_1059521").unwrap();
        assert_eq!(id, "bytevc1_720p_1059521");
        assert_eq!(codec, "h265");
        assert_eq!(res, "720p");
        assert_eq!(tbr, Some(1059.521));
    }

    #[test]
    fn element() {
        let html = r#"<div id="cs" class="eyJhIjoxfQ"></div><p id="wci" class="_wafchallengeid">"#;
        assert_eq!(element_attr(html, "cs", "class").as_deref(), Some("eyJhIjoxfQ"));
        assert_eq!(element_attr(html, "wci", "class").as_deref(), Some("_wafchallengeid"));
    }
}
