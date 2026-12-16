//! YouTube videos, ported from yt-dlp's `extractor/youtube/_video.py` and `_base.py`.
//!
//! Flow: download the watch page → pick InnerTube clients → call the `player`
//! API for each → solve the player's JS challenges (n / signature) → build formats.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use regex::Regex;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::context::Context;
use crate::error::{Error, Result};
use crate::http::Request;
use crate::info::{Extracted, Format, LiveStatus, MediaInfo, Protocol, Subtitle, Thumbnail};
use crate::jsc::{ChallengeRequest, ChallengeType};
use crate::utils::{
    jarr, jbool, jint, jstr, jstring, mimetype2ext, parse_codecs, parse_iso8601, parse_qs, qs_first, search_json,
    update_url_query, yt_text,
};

const IE: &str = "youtube";
const CHUNK_SIZE: u64 = 10 << 20;
const SUBTITLE_FORMATS: &[&str] = &["json3", "srv1", "srv2", "srv3", "ttml", "srt", "vtt"];

// ---------------------------------------------------------------- URLs

fn id_re() -> Regex {
    Regex::new(r"^[0-9A-Za-z_-]{11}$").expect("valid regex")
}

/// The 11-character video id in `url`, if this is a YouTube video URL (or a bare id).
pub fn video_id(url: &str) -> Option<String> {
    let url = url.trim();
    let re = id_re();
    if re.is_match(url) {
        return Some(url.to_owned());
    }
    let with_scheme = if url.contains("://") { url.to_owned() } else { format!("https://{url}") };
    let u = url::Url::parse(&with_scheme).ok()?;
    let host = u.host_str()?.trim_start_matches("www.").trim_start_matches("m.").to_ascii_lowercase();
    let segs: Vec<&str> = u.path_segments().map(|s| s.filter(|x| !x.is_empty()).collect()).unwrap_or_default();
    let candidate = match host.as_str() {
        "youtu.be" => segs.first().map(|s| s.to_string()),
        "youtube.com" | "music.youtube.com" | "youtube-nocookie.com" | "gaming.youtube.com" => {
            match segs.first().copied() {
                Some("watch") | None => qs_first(&parse_qs(&with_scheme), "v"),
                Some("shorts" | "embed" | "live" | "v" | "e") => segs.get(1).map(|s| s.to_string()),
                _ => None,
            }
        }
        _ => None,
    }?;
    re.is_match(&candidate).then_some(candidate)
}

pub fn suitable(url: &str) -> bool {
    video_id(url).is_some()
}

// ---------------------------------------------------------------- clients

#[derive(Debug, Clone, Copy, Default)]
struct Gvs {
    required: bool,
    not_required_with_player_token: bool,
    // Not acted on yet: Raven does not detect YouTube Premium accounts.
    #[allow(dead_code)]
    not_required_for_premium: bool,
}

const GVS_NONE: Gvs = Gvs { required: false, not_required_with_player_token: false, not_required_for_premium: false };
const GVS_WEB: Gvs = Gvs { required: true, not_required_with_player_token: false, not_required_for_premium: true };
const GVS_ANDROID: Gvs = Gvs { required: true, not_required_with_player_token: true, not_required_for_premium: false };
const GVS_REQ: Gvs = Gvs { required: true, not_required_with_player_token: false, not_required_for_premium: false };

/// An InnerTube client (the "app" we pretend to be when asking for streams).
#[derive(Debug, Clone)]
struct Client {
    name: &'static str,
    host: &'static str,
    client_name: &'static str,
    client_version: &'static str,
    client_id: u32,
    user_agent: Option<&'static str>,
    extra: &'static [(&'static str, &'static str)],
    require_js_player: bool,
    supports_cookies: bool,
    require_auth: bool,
    force_sts_suffix: Option<&'static str>,
    discard_fetched_config: bool,
    /// GVS PO token policy for https, dash, hls.
    gvs: [Gvs; 3],
}

const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15,gzip(gfe)";

fn clients() -> Vec<Client> {
    let base = Client {
        name: "",
        host: "www.youtube.com",
        client_name: "",
        client_version: "",
        client_id: 0,
        user_agent: None,
        extra: &[],
        require_js_player: true,
        supports_cookies: false,
        require_auth: false,
        force_sts_suffix: None,
        discard_fetched_config: false,
        gvs: [GVS_NONE; 3],
    };
    let web_gvs = [GVS_WEB, GVS_WEB, GVS_NONE];
    let android_gvs = [GVS_ANDROID, GVS_ANDROID, GVS_NONE];
    vec![
        Client {
            name: "web",
            client_name: "WEB",
            client_version: "2.20260708.00.00",
            client_id: 1,
            supports_cookies: true,
            gvs: web_gvs,
            ..base.clone()
        },
        Client {
            name: "web_safari",
            client_name: "WEB",
            client_version: "2.20260708.00.00",
            client_id: 1,
            user_agent: Some(SAFARI_UA),
            supports_cookies: true,
            gvs: web_gvs,
            ..base.clone()
        },
        Client {
            name: "web_embedded",
            client_name: "WEB_EMBEDDED_PLAYER",
            client_version: "2.20260708.00.00",
            client_id: 56,
            user_agent: Some(SAFARI_UA),
            supports_cookies: true,
            gvs: web_gvs,
            ..base.clone()
        },
        Client {
            name: "web_music",
            host: "music.youtube.com",
            client_name: "WEB_REMIX",
            client_version: "1.20260707.12.00",
            client_id: 67,
            supports_cookies: true,
            gvs: web_gvs,
            ..base.clone()
        },
        Client {
            name: "web_creator",
            client_name: "WEB_CREATOR",
            client_version: "1.20260708.06.00",
            client_id: 62,
            supports_cookies: true,
            require_auth: true,
            gvs: web_gvs,
            ..base.clone()
        },
        Client {
            name: "android",
            client_name: "ANDROID",
            client_version: "21.26.364",
            client_id: 3,
            user_agent: Some("com.google.android.youtube/21.26.364 (Linux; U; Android 11) gzip"),
            extra: &[("androidSdkVersion", "30"), ("osName", "Android"), ("osVersion", "11")],
            require_js_player: false,
            gvs: android_gvs,
            ..base.clone()
        },
        Client {
            name: "android_vr",
            client_name: "ANDROID_VR",
            client_version: "1.65.10",
            client_id: 28,
            user_agent: Some(
                "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
            ),
            extra: &[
                ("deviceMake", "Oculus"),
                ("deviceModel", "Quest 3"),
                ("androidSdkVersion", "32"),
                ("osName", "Android"),
                ("osVersion", "12L"),
            ],
            require_js_player: false,
            gvs: android_gvs,
            ..base.clone()
        },
        Client {
            name: "ios",
            client_name: "IOS",
            client_version: "21.26.4",
            client_id: 5,
            user_agent: Some("com.google.ios.youtube/21.26.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)"),
            extra: &[
                ("deviceMake", "Apple"),
                ("deviceModel", "iPhone16,2"),
                ("osName", "iPhone"),
                ("osVersion", "18.3.2.22D82"),
            ],
            require_js_player: false,
            gvs: [GVS_ANDROID, GVS_NONE, GVS_ANDROID],
            ..base.clone()
        },
        Client {
            name: "ios_producer",
            client_name: "IOS_PRODUCER",
            client_version: "0.147.945",
            client_id: 92,
            user_agent: Some("com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)"),
            extra: &[
                ("deviceMake", "Apple"),
                ("deviceModel", "iPhone16,2"),
                ("osName", "iPhone"),
                ("osVersion", "18.3.2.22D82"),
            ],
            require_js_player: false,
            ..base.clone()
        },
        Client {
            name: "visionos",
            client_name: "VISIONOS",
            client_version: "1.02",
            client_id: 101,
            user_agent: Some(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
            ),
            extra: &[
                ("deviceMake", "Apple"),
                ("deviceModel", "RealityDevice17,1"),
                ("osName", "visionOS"),
                ("osVersion", "26.5.23O471"),
            ],
            require_js_player: false,
            ..base.clone()
        },
        Client {
            name: "mweb",
            client_name: "MWEB",
            client_version: "2.20260708.05.00",
            client_id: 2,
            user_agent: Some(
                "Mozilla/5.0 (iPad; CPU OS 16_7_10 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1,gzip(gfe)",
            ),
            supports_cookies: true,
            gvs: web_gvs,
            ..base.clone()
        },
        Client {
            name: "tv",
            client_name: "TVHTML5",
            client_version: "7.20260707.07.00",
            client_id: 7,
            user_agent: Some(
                "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)",
            ),
            supports_cookies: true,
            force_sts_suffix: Some("001"),
            ..base.clone()
        },
        Client {
            name: "tv_downgraded",
            client_name: "TVHTML5",
            client_version: "5.20260707",
            client_id: 7,
            user_agent: Some("Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version"),
            supports_cookies: true,
            force_sts_suffix: Some("001"),
            discard_fetched_config: true,
            ..base.clone()
        },
        Client {
            name: "tv_samsung",
            client_name: "TVHTML5",
            client_version: "5.20260707",
            client_id: 7,
            user_agent: Some(
                "Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1",
            ),
            extra: &[
                ("deviceMake", "Samsung"),
                ("deviceModel", "UKS9800"),
                ("osName", "Tizen"),
                ("osVersion", "2.4.0"),
            ],
            supports_cookies: true,
            discard_fetched_config: true,
            ..base.clone()
        },
        Client {
            name: "tv_simply",
            client_name: "TVHTML5_SIMPLY",
            client_version: "1.0",
            client_id: 75,
            force_sts_suffix: Some("001"),
            gvs: [GVS_REQ, GVS_REQ, GVS_NONE],
            ..base
        },
    ]
}

fn client(name: &str) -> Option<Client> {
    clients().into_iter().find(|c| c.name == name)
}

impl Client {
    fn default_context(&self) -> Value {
        let mut c = serde_json::Map::new();
        c.insert("clientName".into(), json!(self.client_name));
        c.insert("clientVersion".into(), json!(self.client_version));
        if let Some(ua) = self.user_agent {
            c.insert("userAgent".into(), json!(ua));
        }
        for (k, v) in self.extra {
            let value = if *k == "androidSdkVersion" { json!(v.parse::<u32>().unwrap_or(30)) } else { json!(v) };
            c.insert((*k).into(), value);
        }
        let mut ctx = json!({ "client": c });
        if self.name.ends_with("_embedded") {
            ctx["thirdParty"] = json!({ "embedUrl": "https://www.reddit.com/" });
        }
        ctx
    }

    fn config_url(&self, video_id: &str) -> Option<String> {
        Some(match self.name {
            "mweb" => "https://m.youtube.com".into(),
            "web" | "web_safari" => "https://www.youtube.com".into(),
            "web_music" => "https://music.youtube.com".into(),
            "web_creator" => "https://studio.youtube.com".into(),
            "web_embedded" => format!("https://www.youtube.com/embed/{video_id}?html5=1"),
            "tv" | "tv_downgraded" | "tv_samsung" => "https://www.youtube.com/tv".into(),
            _ => return None,
        })
    }

    fn short_name(&self) -> String {
        let mut parts = self.name.split('_');
        let main = parts.next().unwrap_or("");
        let rest: String = parts.filter_map(|p| p.chars().next()).collect();
        let main: String = main.chars().take(4).collect();
        if rest.is_empty() { main.to_uppercase() } else { format!("{main}-{rest}").to_uppercase() }
    }
}

// ---------------------------------------------------------------- player JS variants

/// (sts suffix, variant, path below /s/player/<id>/)
const PLAYER_VARIANTS: &[(&str, &str, &str)] = &[
    ("", "main", "player_ias.vflset/en_US/base.js"),
    ("", "tcc", "player_ias_tcc.vflset/en_US/base.js"),
    ("", "tce", "player_ias_tce.vflset/en_US/base.js"),
    ("", "es6", "player_es6.vflset/en_US/base.js"),
    ("", "es6_tcc", "player_es6_tcc.vflset/en_US/base.js"),
    ("", "es6_tce", "player_es6_tce.vflset/en_US/base.js"),
    ("", "tv", "tv-player-ias.vflset/tv-player-ias.js"),
    ("", "tv_tcc", "tv-player-ias-tcc.vflset/tv-player-ias-tcc.js"),
    ("", "tv_tce", "tv-player-ias-tce.vflset/tv-player-ias-tce.js"),
    ("", "tv_es6", "tv-player-es6.vflset/tv-player-es6.js"),
    ("", "tv_es6_tcc", "tv-player-es6-tcc.vflset/tv-player-es6-tcc.js"),
    ("", "tv_es6_tce", "tv-player-es6-tce.vflset/tv-player-es6-tce.js"),
    ("", "phone", "player-plasma-ias-phone-en_US.vflset/base.js"),
    ("", "phone_tcc", "player-plasma-ias-phone-tcc-en_US.vflset/base.js"),
    ("", "phone_tce", "player-plasma-ias-phone-tce-en_US.vflset/base.js"),
    ("", "plasma_es6", "player-plasma-es6-en_US.vflset/base.js"),
    ("", "plasma_es6_tcc", "player-plasma-es6-tcc-en_US.vflset/base.js"),
    ("", "plasma_es6_tce", "player-plasma-es6-tce-en_US.vflset/base.js"),
    ("", "embed", "player_embed.vflset/en_US/base.js"),
    ("", "embed_tcc", "player_embed_tcc.vflset/en_US/base.js"),
    ("", "embed_tce", "player_embed_tce.vflset/en_US/base.js"),
    ("", "embed_es6", "player_embed_es6.vflset/en_US/base.js"),
    ("", "embed_es6_tcc", "player_embed_es6_tcc.vflset/en_US/base.js"),
    ("", "embed_es6_tce", "player_embed_es6_tce.vflset/en_US/base.js"),
    ("", "house", "house_brand_player.vflset/en_US/base.js"),
    ("", "house_es6", "house_brand_player_es6.vflset/en_US/base.js"),
    ("001", "tcl", "player_ias_tcl.vflset/en_US/base.js"),
    ("001", "es6_tcl", "player_es6_tcl.vflset/en_US/base.js"),
    ("001", "tv_tcl", "tv-player-ias-tcl.vflset/tv-player-ias-tcl.js"),
    ("001", "tv_es6_tcl", "tv-player-es6-tcl.vflset/tv-player-es6-tcl.js"),
    ("001", "phone_tcl", "player-plasma-ias-phone-tcl-en_US.vflset/base.js"),
    ("001", "plasma_es6_tcl", "player-plasma-es6-tcl-en_US.vflset/base.js"),
    ("001", "embed_tcl", "player_embed_tcl.vflset/en_US/base.js"),
    ("001", "embed_es6_tcl", "player_embed_es6_tcl.vflset/en_US/base.js"),
];

/// Default variant to use per STS suffix, and per-player overrides (yt-dlp defaults).
fn default_variant(suffix: &str, player_id: &str) -> Option<&'static str> {
    match (suffix, player_id) {
        ("001", "75013312") => Some("tv_tcl"),
        ("", _) => Some("tv"),
        ("001", _) => Some("tcl"),
        _ => None,
    }
}

fn variant_path(variant: &str) -> Option<(&'static str, &'static str)> {
    PLAYER_VARIANTS.iter().find(|(_, v, _)| *v == variant).map(|(s, _, p)| (*s, *p))
}

fn player_id_of(url: &str) -> Option<String> {
    crate::utils::search_regex(url, r"/s/player/([a-fA-F0-9]{8,})/")
}

/// (suffix, variant) of a player path, allowing other locales than en_US.
fn variant_of_path(path: &str) -> Option<(&'static str, &'static str)> {
    for (s, v, p) in PLAYER_VARIANTS {
        if *p == path {
            return Some((s, v));
        }
        let pat = format!("^{}$", regex::escape(p).replace("en_US", "[a-zA-Z0-9_]+"));
        if Regex::new(&pat).is_ok_and(|re| re.is_match(path)) {
            return Some((s, v));
        }
    }
    None
}

// ---------------------------------------------------------------- extractor state

struct Yt<'a> {
    ctx: &'a Context,
    video_id: String,
    player_js: Mutex<HashMap<String, String>>,
    sts: Mutex<HashMap<String, i64>>,
    n_results: Mutex<HashMap<(String, String), String>>,
    sig_specs: Mutex<HashMap<(String, usize), Vec<usize>>>,
}

struct PlayerResponse {
    client: Client,
    pr: Value,
    player_url: Option<String>,
    player_token_provided: bool,
}

impl<'a> Yt<'a> {
    fn arg(&self, key: &str) -> Vec<String> {
        self.ctx.opts.extractor_arg(IE, key).map(<[String]>::to_vec).unwrap_or_default()
    }

    fn info(&self, msg: &str) {
        self.ctx.to_screen(IE, Some(&self.video_id), msg);
    }

    // ------------------------------------------------------------ cookies / auth

    fn cookie(&self, name: &str) -> Option<String> {
        self.ctx.http.cookie("https://www.youtube.com/", name)
    }

    fn sid_cookies(&self) -> (Option<String>, Option<String>, Option<String>) {
        let sapisid = self.cookie("SAPISID");
        let p3 = self.cookie("__Secure-3PAPISID");
        let p1 = self.cookie("__Secure-1PAPISID");
        (sapisid.or_else(|| p3.clone()), p1, p3)
    }

    fn is_authenticated(&self) -> bool {
        let (a, b, c) = self.sid_cookies();
        self.cookie("LOGIN_INFO").is_some() && (a.is_some() || b.is_some() || c.is_some())
    }

    fn init_cookies(&self) {
        let mut pref: Vec<(String, String)> = self
            .cookie("PREF")
            .map(|p| url::form_urlencoded::parse(p.as_bytes()).into_owned().collect())
            .unwrap_or_default();
        pref.retain(|(k, _)| k != "hl" && k != "tz");
        pref.push(("hl".into(), "en".into()));
        pref.push(("tz".into(), "UTC".into()));
        let value = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pref).finish();
        self.ctx.http.set_cookie(".youtube.com", "PREF", &value);
        if !self.is_authenticated() {
            let socs = self.cookie("SOCS");
            if socs.is_none_or(|s| s.starts_with("CAA")) {
                self.ctx.http.set_cookie(".youtube.com", "SOCS", "CAI");
            }
        }
    }

    fn sid_authorization(&self, origin: &str, user_session_id: Option<&str>) -> Option<String> {
        let (sapisid, p1, p3) = self.sid_cookies();
        let ts = crate::utils::now_unix().to_string();
        let mut out = Vec::new();
        for (scheme, sid) in [("SAPISIDHASH", sapisid), ("SAPISID1PHASH", p1), ("SAPISID3PHASH", p3)] {
            let Some(sid) = sid else { continue };
            let mut parts = Vec::new();
            if let Some(u) = user_session_id {
                parts.push(u.to_owned());
            }
            parts.extend([ts.clone(), sid, origin.to_owned()]);
            let hash = hex::encode(Sha1::digest(parts.join(" ").as_bytes()));
            let mut v = format!("{scheme} {ts}_{hash}");
            if user_session_id.is_some() {
                v.push_str("_u");
            }
            out.push(v);
        }
        (!out.is_empty()).then(|| out.join(" "))
    }

    fn api_headers(&self, c: &Client, ytcfg: &Value, visitor_data: Option<&str>) -> Vec<(String, String)> {
        let origin = format!("https://{}", c.host);
        let version = jstr(ytcfg, "/INNERTUBE_CLIENT_VERSION")
            .or_else(|| jstr(ytcfg, "/INNERTUBE_CONTEXT/client/clientVersion"))
            .unwrap_or(c.client_version);
        let ua =
            jstr(ytcfg, "/INNERTUBE_CONTEXT/client/userAgent").map(str::to_owned).or(c.user_agent.map(str::to_owned));
        let mut h = vec![
            ("X-YouTube-Client-Name".to_owned(), c.client_id.to_string()),
            ("X-YouTube-Client-Version".to_owned(), version.to_owned()),
            ("Origin".to_owned(), origin.clone()),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ];
        if let Some(ua) = ua {
            h.push(("User-Agent".into(), ua));
        }
        if let Some(v) = visitor_data {
            h.push(("X-Goog-Visitor-Id".into(), v.to_owned()));
        }
        if self.is_authenticated() && c.supports_cookies {
            let data_sync = self
                .ctx
                .opts
                .extractor_arg_first(IE, "data_sync_id")
                .map(str::to_owned)
                .or_else(|| jstring(ytcfg, "/DATASYNC_ID"));
            let (delegated, user) = match data_sync.as_deref().map(|d| d.split_once("||").unwrap_or((d, ""))) {
                Some((first, "")) => (None, Some(first.to_owned())),
                Some((first, second)) => (Some(first.to_owned()), Some(second.to_owned())),
                None => (None, None),
            };
            let session_index = jint(ytcfg, "/SESSION_INDEX");
            if let Some(d) = &delegated {
                h.push(("X-Goog-PageId".into(), d.clone()));
            }
            if delegated.is_some() || session_index.is_some() {
                h.push(("X-Goog-AuthUser".into(), session_index.unwrap_or(0).to_string()));
            }
            if let Some(auth) = self.sid_authorization(&origin, user.as_deref()) {
                h.push(("Authorization".into(), auth));
                h.push(("X-Origin".into(), origin));
            }
            if jbool(ytcfg, "/LOGGED_IN") == Some(true) {
                h.push(("X-Youtube-Bootstrap-Logged-In".into(), "true".into()));
            }
        }
        h
    }

    // ------------------------------------------------------------ pages and configs

    fn extract_ytcfg(page: &str) -> Value {
        search_json(page, r"ytcfg\.set\s*\(\s*").filter(Value::is_object).unwrap_or_else(|| json!({}))
    }

    async fn download_webpage(&self) -> Result<Option<String>> {
        if self.arg("player_skip").iter().any(|s| s == "webpage") {
            return Ok(None);
        }
        self.info("Downloading webpage");
        let url = format!("https://www.youtube.com/watch?v={}&bpctr=9999999999&has_verified=1", self.video_id);
        match self.ctx.http.text(&Request::get(url)).await {
            Ok((t, _)) => Ok(Some(t)),
            Err(e) => {
                self.ctx.warn(&format!("[youtube] {}: Unable to download webpage: {e}", self.video_id));
                Ok(None)
            }
        }
    }

    async fn download_ytcfg(&self, c: &Client) -> Value {
        let Some(url) = c.config_url(&self.video_id) else { return json!({}) };
        if c.require_auth && !self.is_authenticated() {
            return json!({});
        }
        self.info(&format!("Downloading {} client config", c.name.replace('_', " ")));
        let mut req = Request::get(url);
        if let Some(ua) = c.user_agent {
            req = req.header("User-Agent", ua);
        }
        if c.name.ends_with("_embedded") {
            req = req.header("Referer", "https://www.reddit.com/");
        }
        let page = match self.ctx.http.text(&req).await {
            Ok((p, _)) => p,
            Err(e) => {
                self.ctx.debug(&format!("[youtube] failed to download {} config: {e}", c.name));
                return json!({});
            }
        };
        let mut cfg = Self::extract_ytcfg(&page);
        if c.name.ends_with("_embedded") {
            cfg["INNERTUBE_CONTEXT"]["thirdParty"] = json!({"embedUrl": "https://www.reddit.com/"});
        }
        if c.name == "tv" && !self.is_authenticated() {
            if let Some(ci) = cfg.pointer_mut("/INNERTUBE_CONTEXT/client/configInfo").and_then(Value::as_object_mut) {
                ci.remove("appInstallData");
            }
        }
        cfg
    }

    // ------------------------------------------------------------ player JS

    fn raw_player_url(cfgs: &[&Value]) -> Option<String> {
        for cfg in cfgs {
            if let Some(u) = jstr(cfg, "/PLAYER_JS_URL") {
                return Some(u.to_owned());
            }
            if let Some(m) = cfg.pointer("/WEB_PLAYER_CONTEXT_CONFIGS").and_then(Value::as_object) {
                for v in m.values() {
                    if let Some(u) = v.get("jsUrl").and_then(Value::as_str) {
                        return Some(u.to_owned());
                    }
                }
            }
        }
        None
    }

    /// Apply yt-dlp's default player variant overrides and make the URL absolute.
    async fn resolve_player_url(&self, player_id: &str, path: &str) -> String {
        let actual = self.arg("player_js_variant").iter().any(|v| v == "actual");
        let mut final_path = path.to_owned();
        if !actual {
            let suffix = match variant_of_path(path) {
                Some((s, _)) => Some(s.to_owned()),
                None => {
                    let url = format!("https://www.youtube.com/s/player/{player_id}/{path}");
                    self.signature_timestamp(&url, &json!({}))
                        .await
                        .map(|sts| sts.to_string().get(5..).unwrap_or("").to_owned())
                }
            };
            if let Some(suffix) = suffix {
                if let Some(v) = default_variant(&suffix, player_id) {
                    if let Some((_, p)) = variant_path(v) {
                        final_path = p.to_owned();
                    }
                }
            }
        }
        format!("https://www.youtube.com/s/player/{player_id}/{final_path}")
    }

    async fn player_url_for(&self, c: &Client, cfgs: &[&Value]) -> Option<String> {
        if !c.require_js_player || self.arg("player_skip").iter().any(|s| s == "js") {
            return None;
        }
        let raw = Self::raw_player_url(cfgs)?;
        let id = player_id_of(&raw)?;
        if let Some(suffix) = c.force_sts_suffix {
            let v = default_variant(suffix, "")?;
            let (_, p) = variant_path(v)?;
            return Some(self.resolve_player_url(&id, p).await);
        }
        let path = raw.split(&format!("/s/player/{id}/")).nth(1).unwrap_or("").split('?').next().unwrap_or("");
        Some(self.resolve_player_url(&id, path).await)
    }

    async fn load_player(&self, url: &str) -> Option<String> {
        if let Some(code) = self.player_js.lock().ok()?.get(url) {
            return Some(code.clone());
        }
        let id = player_id_of(url).unwrap_or_default();
        self.info(&format!("Downloading player {id}"));
        match self.ctx.http.get_text(url).await {
            Ok(code) => {
                self.player_js.lock().ok()?.insert(url.to_owned(), code.clone());
                Some(code)
            }
            Err(e) => {
                self.ctx.warn(&format!("[youtube] {}: Download of player {id} failed: {e}", self.video_id));
                None
            }
        }
    }

    async fn signature_timestamp(&self, player_url: &str, ytcfg: &Value) -> Option<i64> {
        if let Some(sts) = jint(ytcfg, "/STS") {
            return Some(sts);
        }
        if let Some(s) = self.sts.lock().ok()?.get(player_url) {
            return Some(*s);
        }
        let code = self.load_player(player_url).await?;
        let sts: i64 =
            crate::utils::search_regex(&code, r"(?:signatureTimestamp|sts)\s*:\s*([0-9]{5,8})")?.parse().ok()?;
        self.sts.lock().ok()?.insert(player_url.to_owned(), sts);
        Some(sts)
    }

    fn cache_key(player_url: &str) -> String {
        let id = player_id_of(player_url).unwrap_or_default();
        let path = player_url.split(&format!("/s/player/{id}/")).nth(1).unwrap_or("");
        let variant = variant_of_path(path).map(|(_, v)| v.to_owned()).unwrap_or_else(|| {
            path.trim_end_matches(".js").chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
        });
        format!("{id}-{variant}")
    }

    /// Solve all n and signature challenges for one player in a single runtime call.
    async fn solve_challenges(&self, player_url: &str, n: &HashSet<String>, sig_lens: &HashSet<usize>) {
        let key = Self::cache_key(player_url);
        let mut sig_needed: Vec<usize> = Vec::new();
        for len in sig_lens {
            if self.sig_specs.lock().map(|m| m.contains_key(&(player_url.to_owned(), *len))).unwrap_or(false) {
                continue;
            }
            if let Some(spec) = self.ctx.cache.load("youtube-sigfuncs", &format!("{key}-{len}")) {
                if let Some(spec) = serde_json::from_value::<Vec<usize>>(spec).ok().filter(|s| s.len() <= *len) {
                    self.sig_specs.lock().unwrap().insert((player_url.to_owned(), *len), spec);
                    continue;
                }
            }
            sig_needed.push(*len);
        }
        let n_needed: Vec<String> = n
            .iter()
            .filter(|c| !self.n_results.lock().unwrap().contains_key(&(player_url.to_owned(), (*c).clone())))
            .cloned()
            .collect();
        if n_needed.is_empty() && sig_needed.is_empty() {
            return;
        }
        let Some(rt) = self.ctx.js_runtime().await.cloned() else { return };
        // The preprocessed player skips the slow parse step (minutes with QuickJS).
        let pre_key = format!("{key}-ejs{}", crate::jsc::EJS_VERSION);
        let cached_pre = self.ctx.cache.load("youtube-jsc", &pre_key).and_then(|v| v.as_str().map(str::to_owned));
        let code = match &cached_pre {
            Some(_) => None,
            None => match self.load_player(player_url).await {
                Some(c) => Some(c),
                None => return,
            },
        };
        let mut requests = Vec::new();
        if !n_needed.is_empty() {
            requests.push(ChallengeRequest { kind: ChallengeType::N, challenges: n_needed.clone() });
        }
        if !sig_needed.is_empty() {
            // Solving the string chr(0)..chr(len-1) yields the permutation used for every signature of that length.
            let challenges =
                sig_needed.iter().map(|len| (0..*len as u32).filter_map(char::from_u32).collect()).collect();
            requests.push(ChallengeRequest { kind: ChallengeType::Sig, challenges });
        }
        let slow_note = if rt.kind == crate::jsc::RuntimeKind::BuiltinQuickJs && cached_pre.is_none() {
            " (the first run for each player version is slow, often several minutes; install deno or node to speed it up)"
        } else {
            ""
        };
        self.info(&format!("Solving JS challenges using {}{slow_note}", rt.kind.name()));
        let started = std::time::Instant::now();
        let mut result = match (&cached_pre, &code) {
            (Some(pre), _) => crate::jsc::solve(&rt, crate::jsc::Player::Preprocessed(pre), &requests).await,
            (None, Some(c)) => crate::jsc::solve(&rt, crate::jsc::Player::Raw(c), &requests).await,
            (None, None) => return,
        };
        if result.is_err() && cached_pre.is_some() {
            self.ctx.debug("[jsc] cached preprocessed player failed; solving with the full player");
            if let Some(c) = self.load_player(player_url).await {
                result = crate::jsc::solve(&rt, crate::jsc::Player::Raw(&c), &requests).await;
            }
        }
        match result {
            Ok(solved) => {
                self.ctx.debug(&format!("[jsc] solved in {:.2}s", started.elapsed().as_secs_f64()));
                if let Some(pre) = &solved.preprocessed {
                    self.ctx.cache.store("youtube-jsc", &pre_key, &Value::String(pre.clone()));
                }
                for (req, sol) in requests.iter().zip(solved.solutions) {
                    let map = match sol {
                        Ok(m) => m,
                        Err(e) => {
                            self.ctx
                                .warn(&format!("[youtube] {}: {:?} challenge failed: {e}", self.video_id, req.kind));
                            continue;
                        }
                    };
                    for (challenge, result) in map {
                        match req.kind {
                            ChallengeType::N => {
                                self.n_results.lock().unwrap().insert((player_url.to_owned(), challenge), result);
                            }
                            ChallengeType::Sig => {
                                let len = challenge.chars().count();
                                let spec: Vec<usize> = result.chars().map(|c| c as usize).collect();
                                self.ctx.cache.store("youtube-sigfuncs", &format!("{key}-{len}"), &json!(spec));
                                self.sig_specs.lock().unwrap().insert((player_url.to_owned(), len), spec);
                            }
                        }
                    }
                }
            }
            Err(e) => self.ctx.warn(&format!("[youtube] {}: {e}", self.video_id)),
        }
    }

    // ------------------------------------------------------------ player responses

    fn po_token(&self, client: &str, context: &str) -> Option<String> {
        for t in self.ctx.opts.extractor_arg(IE, "po_token").unwrap_or(&[]) {
            let (meta, tok) = t.split_once('+')?;
            let (c, ctxname) = meta.split_once('.').unwrap_or((meta, "gvs"));
            if c.eq_ignore_ascii_case(client) && ctxname.eq_ignore_ascii_case(context) {
                let tok = url::form_urlencoded::parse(format!("x={tok}").as_bytes())
                    .next()
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                return Some(tok);
            }
        }
        None
    }

    async fn player_api(
        &self,
        c: &Client,
        ytcfg: &Value,
        player_url: Option<&str>,
        visitor_data: Option<&str>,
        po_token: Option<&str>,
    ) -> Result<Value> {
        let mut context =
            ytcfg.get("INNERTUBE_CONTEXT").cloned().filter(Value::is_object).unwrap_or_else(|| c.default_context());
        context["client"]["hl"] = json!("en");
        context["client"]["timeZone"] = json!("UTC");
        context["client"]["utcOffsetMinutes"] = json!(0);
        let mut playback = json!({"html5Preference": "HTML5_PREF_WANTS"});
        if let Some(url) = player_url {
            if let Some(sts) = self.signature_timestamp(url, ytcfg).await {
                playback["signatureTimestamp"] = json!(sts);
            }
        }
        if c.name.ends_with("_embedded") {
            if let Some(f) = ytcfg
                .pointer("/WEB_PLAYER_CONTEXT_CONFIGS/WEB_PLAYER_CONTEXT_CONFIG_ID_EMBEDDED_PLAYER/encryptedHostFlags")
            {
                playback["encryptedHostFlags"] = f.clone();
            }
        }
        let mut body = json!({
            "context": context,
            "videoId": self.video_id,
            "playbackContext": {"contentPlaybackContext": playback},
            "contentCheckOk": true,
            "racyCheckOk": true,
        });
        if let Some(p) = self.ctx.opts.extractor_arg_first(IE, "player_params") {
            body["params"] = json!(p);
        }
        if let Some(t) = po_token {
            body["serviceIntegrityDimensions"] = json!({"poToken": t});
        }
        let host = self.ctx.opts.extractor_arg_first(IE, "innertube_host").unwrap_or(c.host);
        let mut req = Request::post(format!("https://{host}/youtubei/v1/player"))
            .query("prettyPrint", "false")
            .json(body)
            .headers(self.api_headers(c, ytcfg, visitor_data));
        if let Some(key) = self.ctx.opts.extractor_arg_first(IE, "innertube_key") {
            req = req.query("key", key);
        }
        self.info(&format!("Downloading {} player API JSON", c.name.replace('_', " ")));
        let mut last_err = None;
        for _ in 0..3 {
            match self.ctx.http.json(&req).await {
                Ok(v) => {
                    if let Some(msg) = jstr(&v, "/error/message") {
                        return Err(Error::Extractor(format!("YouTube said: {msg}")));
                    }
                    return Ok(v);
                }
                Err(e) if e.is_forbidden() => return Err(e),
                Err(e) => last_err = Some(e),
            }
            self.ctx.sleep_between_requests().await;
        }
        Err(last_err.unwrap_or_else(|| Error::extractor("player API request failed")))
    }

    fn requested_clients(&self, js_available: bool) -> Vec<String> {
        let authed = self.is_authenticated();
        let defaults: Vec<&str> = if authed {
            vec!["tv_downgraded", "web"]
        } else if js_available {
            vec!["tv_samsung", "visionos"]
        } else {
            vec!["visionos"]
        };
        let mut requested: Vec<String> = Vec::new();
        let mut excluded: Vec<String> = Vec::new();
        let all: Vec<String> = clients().iter().map(|c| c.name.to_owned()).collect();
        for c in self.arg("player_client") {
            match c.as_str() {
                "default" => requested.extend(defaults.iter().map(|s| s.to_string())),
                "all" => requested.extend(all.iter().cloned()),
                x if x.starts_with('-') => excluded.push(x[1..].to_owned()),
                x if all.iter().any(|a| a == x) => requested.push(x.to_owned()),
                x => self.ctx.warn(&format!("[youtube] Skipping unsupported client \"{x}\"")),
            }
        }
        if requested.is_empty() {
            requested.extend(defaults.iter().map(|s| s.to_string()));
        }
        requested.retain(|c| !excluded.contains(c));
        if authed {
            requested.retain(|name| {
                let ok = client(name).is_some_and(|c| c.supports_cookies);
                if !ok {
                    self.ctx.warn(&format!("[youtube] Skipping client \"{name}\" since it does not support cookies"));
                }
                ok
            });
        }
        let mut seen = HashSet::new();
        requested.retain(|c| seen.insert(c.clone()));
        requested
    }

    fn is_agegated(pr: &Value) -> bool {
        if pr.pointer("/playabilityStatus/desktopLegacyAgeGateReason").is_some() {
            return true;
        }
        let reasons = [jstr(pr, "/playabilityStatus/status"), jstr(pr, "/playabilityStatus/reason")];
        reasons.iter().flatten().any(|r| {
            let r = r.to_ascii_lowercase();
            ["confirm your age", "age-restricted", "inappropriate", "age_verification_required", "age_check_required"]
                .iter()
                .any(|x| r.contains(x))
        })
    }

    async fn player_responses(
        &self,
        webpage: Option<&str>,
        webpage_ytcfg: &Value,
        initial_pr: Option<&Value>,
    ) -> Result<Vec<PlayerResponse>> {
        let js_available = !self.arg("player_skip").iter().any(|s| s == "js") && self.ctx.js_runtime().await.is_some();
        let mut queue: Vec<String> = self.requested_clients(js_available);
        if !js_available && self.arg("player_client").is_empty() {
            self.ctx.debug("[youtube] no JavaScript runtime: using JS-less clients only");
        }
        let excluded: HashSet<String> =
            self.arg("player_client").iter().filter_map(|c| c.strip_prefix('-').map(str::to_owned)).collect();
        let mut used: HashSet<String> = queue.iter().cloned().collect();
        let mut out = Vec::new();
        let mut skipped_other_video = Vec::new();
        let mut visitor_data = self
            .ctx
            .opts
            .extractor_arg_first(IE, "visitor_data")
            .map(str::to_owned)
            .or_else(|| jstring(webpage_ytcfg, "/VISITOR_DATA"))
            .or_else(|| jstring(webpage_ytcfg, "/INNERTUBE_CONTEXT/client/visitorData"))
            .or_else(|| initial_pr.and_then(|p| jstring(p, "/responseContext/visitorData")));
        let mut i = 0;
        while i < queue.len() {
            let name = queue[i].clone();
            i += 1;
            let Some(c) = client(&name) else { continue };
            let mut append = |n: &str, queue: &mut Vec<String>| {
                if !excluded.contains(n) && used.insert(n.to_owned()) {
                    queue.push(n.to_owned());
                }
            };

            let fetched = if name == "web" {
                webpage_ytcfg.clone()
            } else if self.arg("player_skip").iter().any(|s| s == "configs") {
                json!({})
            } else {
                self.download_ytcfg(&c).await
            };
            let player_url = self.player_url_for(&c, &[&fetched, webpage_ytcfg]).await;
            let player_ytcfg = if c.discard_fetched_config { json!({}) } else { fetched };
            visitor_data = visitor_data
                .or_else(|| jstring(&player_ytcfg, "/VISITOR_DATA"))
                .or_else(|| jstring(&player_ytcfg, "/INNERTUBE_CONTEXT/client/visitorData"));

            let use_initial = name == "web" && initial_pr.is_some();
            let player_token = if use_initial { None } else { self.po_token(&name, "player") };
            let pr = if use_initial {
                initial_pr.cloned().unwrap()
            } else {
                match self
                    .player_api(
                        &c,
                        &player_ytcfg,
                        player_url.as_deref(),
                        visitor_data.as_deref(),
                        player_token.as_deref(),
                    )
                    .await
                {
                    Ok(pr) => pr,
                    Err(e) => {
                        self.ctx.warn(&format!("[youtube] {}: {name} client: {e}", self.video_id));
                        continue;
                    }
                }
            };
            visitor_data = visitor_data.or_else(|| jstring(&pr, "/responseContext/visitorData"));

            let pr_id = jstr(&pr, "/videoDetails/videoId");
            if pr_id.is_some_and(|id| id != self.video_id) {
                skipped_other_video.push(name.clone());
                continue;
            }

            let status = jstr(&pr, "/playabilityStatus/status").unwrap_or("").to_owned();
            let is_live = jbool(&pr, "/videoDetails/isLive") == Some(true)
                || jbool(&pr, "/microformat/playerMicroformatRenderer/liveBroadcastDetails/isLiveNow") == Some(true);
            if is_live {
                if !self.is_authenticated() {
                    append("android", &mut queue);
                } else if js_available {
                    append("mweb", &mut queue);
                }
            }
            if (name == "android_vr" || name == "visionos")
                && (status == "UNPLAYABLE" || status == "ERROR")
                && webpage.is_some_and(|w| w.contains("made for kids"))
            {
                append("ios_producer", &mut queue);
                if js_available {
                    append("web_embedded", &mut queue);
                }
            }
            let gated_community =
                status == "LOGIN_REQUIRED" && jstr(&pr, "/playabilityStatus/reason") == Some("Please sign in");
            if gated_community && !c.require_auth && js_available {
                append("web_embedded", &mut queue);
            }
            if Self::is_agegated(&pr) && !name.ends_with("_embedded") && js_available {
                append("web_embedded", &mut queue);
            }
            if Self::is_agegated(&pr) && !self.is_authenticated() {
                self.ctx.warn(&format!(
                    "[youtube] {}: This video is age-restricted; some (or all) formats may be missing without \
                     authentication. Use --cookies to pass the cookies of a logged-in account",
                    self.video_id
                ));
            }
            if !["OK", "LIVE_STREAM_OFFLINE", "AGE_CHECK_REQUIRED", "AGE_VERIFICATION_REQUIRED"]
                .contains(&status.as_str())
            {
                self.ctx.debug(&format!(
                    "[youtube] {}: {name} player response playability status: {status}",
                    self.video_id
                ));
            }
            out.push(PlayerResponse { client: c, pr, player_url, player_token_provided: player_token.is_some() });
        }
        if out.is_empty() {
            if !skipped_other_video.is_empty() {
                return Err(Error::Extractor(
                    "All player responses are invalid. Your IP is likely being blocked by YouTube".into(),
                ));
            }
            return Err(Error::Extractor("Failed to extract any player response".into()));
        }
        Ok(out)
    }

    // ------------------------------------------------------------ formats

    async fn formats(&self, prs: &[PlayerResponse], live: Option<LiveStatus>, duration: Option<f64>) -> Vec<Format> {
        // Pass 1: collect challenges per player.
        let mut n_by_player: HashMap<String, HashSet<String>> = HashMap::new();
        let mut sig_by_player: HashMap<String, HashSet<usize>> = HashMap::new();
        for p in prs {
            let Some(player_url) = &p.player_url else { continue };
            for fs in stream_list(&p.pr) {
                let (url, s) = stream_url(fs);
                if let Some(s) = s {
                    sig_by_player.entry(player_url.clone()).or_default().insert(s.chars().count());
                }
                if let Some(n) = url.as_deref().and_then(|u| qs_first(&parse_qs(u), "n")) {
                    n_by_player.entry(player_url.clone()).or_default().insert(n);
                }
            }
            for key in ["/streamingData/hlsManifestUrl", "/streamingData/dashManifestUrl"] {
                if let Some(n) = jstr(&p.pr, key).and_then(manifest_n) {
                    n_by_player.entry(player_url.clone()).or_default().insert(n);
                }
            }
        }
        let players: HashSet<&String> = n_by_player.keys().chain(sig_by_player.keys()).collect();
        let empty_n = HashSet::new();
        let empty_s = HashSet::new();
        for player in players {
            self.solve_challenges(
                player,
                n_by_player.get(player).unwrap_or(&empty_n),
                sig_by_player.get(player).unwrap_or(&empty_s),
            )
            .await;
        }

        let q_order = [
            "tiny",
            "audio_quality_ultralow",
            "audio_quality_low",
            "audio_quality_medium",
            "audio_quality_high",
            "small",
            "medium",
            "large",
            "hd720",
            "hd1080",
            "hd1440",
            "hd2160",
            "hd2880",
            "highres",
        ];
        let q = |name: &str| q_order.iter().position(|x| *x == name).map(|p| p as f64).unwrap_or(-1.0);
        let skip_bad = !self.arg("formats").iter().any(|f| f == "incomplete");
        let allow_missing_pot = self.arg("formats").iter().any(|f| f == "missing_pot");
        let skip_manifests: HashSet<String> = self.arg("skip").into_iter().collect();

        let mime_re = Regex::new(r#"^((?:[^/]+)/(?:[^;]+))(?:;\s*codecs="([^"]+)")?"#).expect("valid regex");
        let pot_path_re = Regex::new(r"^(.+)(/(?:file|playlist)/index\.m3u8)$").expect("valid regex");
        let mut formats: Vec<Format> = Vec::new();
        let mut stream_ids: HashSet<(String, Option<String>, bool)> = HashSet::new();
        let mut itag_protos: HashMap<String, HashSet<&'static str>> = HashMap::new();
        let mut itag_quality: HashMap<String, String> = HashMap::new();
        let mut warned_sig = false;
        let mut warned_n = false;
        let mut original_lang: Option<String> = None;

        for p in prs {
            let client_name = p.client.name;
            let gvs_needed = |g: Gvs| g.required && !(g.not_required_with_player_token && p.player_token_provided);
            let gvs_token = self.po_token(client_name, "gvs");
            for fs in stream_list(&p.pr) {
                if fs.get("targetDurationSec").is_some() && skip_bad {
                    continue;
                }
                if jstr(fs, "/type") == Some("FORMAT_STREAM_TYPE_OTF") {
                    continue;
                }
                let itag = jint(fs, "/itag").map(|i| i.to_string()).unwrap_or_default();
                let audio_track_id = jstring(fs, "/audioTrack/id");
                let is_drc = jbool(fs, "/isDrc") == Some(true);
                let sid = (itag.clone(), audio_track_id.clone(), is_drc);
                if stream_ids.contains(&sid) {
                    continue;
                }
                let require_pot = itag != "18" && gvs_needed(p.client.gvs[0]);
                if require_pot && gvs_token.is_none() && !allow_missing_pot {
                    self.ctx.debug(&format!(
                        "[youtube] {}: {client_name} client https formats require a GVS PO Token which was not provided; skipping",
                        self.video_id
                    ));
                    continue;
                }
                let (url, enc_sig) = stream_url(fs);
                let Some(mut url) = url else {
                    self.ctx
                        .debug(&format!("[youtube] {}: {client_name} format {itag} has no URL (SABR?)", self.video_id));
                    continue;
                };
                if let Some(s) = &enc_sig {
                    let Some(player) = &p.player_url else { continue };
                    let spec = self.sig_specs.lock().unwrap().get(&(player.clone(), s.chars().count())).cloned();
                    let Some(spec) = spec else {
                        if !warned_sig {
                            warned_sig = true;
                            self.ctx.warn(&format!(
                                "[youtube] {}: Signature solving failed: some formats may be missing",
                                self.video_id
                            ));
                        }
                        continue;
                    };
                    let chars: Vec<char> = s.chars().collect();
                    let solved: String = spec.iter().filter_map(|i| chars.get(*i)).collect();
                    let sp = fs
                        .get("signatureCipher")
                        .and_then(Value::as_str)
                        .map(crate::utils::parse_qs_str)
                        .and_then(|q| qs_first(&q, "sp"))
                        .unwrap_or_else(|| "signature".into());
                    url = update_url_query(&url, &[(&sp, &solved)]);
                }
                if let Some(n) = qs_first(&parse_qs(&url), "n") {
                    let Some(player) = &p.player_url else { continue };
                    let solved = self.n_results.lock().unwrap().get(&(player.clone(), n)).cloned();
                    let Some(solved) = solved else {
                        if !warned_n {
                            warned_n = true;
                            self.ctx.warn(&format!(
                                "[youtube] {}: n challenge solving failed: some formats may be missing",
                                self.video_id
                            ));
                        }
                        continue;
                    };
                    url = update_url_query(&url, &[("n", &solved)]);
                }
                if let Some(t) = &gvs_token {
                    url = update_url_query(&url, &[("pot", t)]);
                }

                // Metadata of the stream.
                let mut quality = jstring(fs, "/quality").unwrap_or_default();
                if quality == "tiny" || quality.is_empty() {
                    if let Some(aq) = jstr(fs, "/audioQuality") {
                        quality = aq.to_ascii_lowercase();
                    }
                }
                if itag == "17" {
                    quality = "tiny".into();
                }
                if !quality.is_empty() {
                    itag_quality.insert(itag.clone(), quality.clone());
                }
                let display_name = jstr(fs, "/audioTrack/displayName").unwrap_or("").to_owned();
                let lang_code = audio_track_id.as_deref().and_then(|id| id.split('.').next()).map(str::to_owned);
                let lang_pref = if display_name.to_lowercase().contains("descriptive") {
                    -10
                } else if display_name.to_lowercase().contains("original") {
                    original_lang = original_lang.or_else(|| lang_code.clone());
                    10
                } else if jbool(fs, "/audioTrack/audioIsDefault") == Some(true) {
                    5
                } else {
                    -1
                };
                let has_drm = fs.get("drmFamilies").is_some();
                if has_drm {
                    continue;
                }
                let tbr = crate::utils::jf64(fs, "/averageBitrate")
                    .or_else(|| crate::utils::jf64(fs, "/bitrate"))
                    .map(|b| b / 1000.0);
                let fmt_duration = crate::utils::jf64(fs, "/approxDurationMs").map(|d| d / 1000.0);
                let damaged = matches!((fmt_duration, duration), (Some(fd), Some(d)) if fd < (d / 2.0).floor());
                let height = jint(fs, "/height").map(|h| h as u32);
                let name = jstring(fs, "/qualityLabel").unwrap_or_else(|| quality.replace("audio_quality_", ""));
                let super_res = parse_qs(&url).get("xtags").is_some_and(|x| {
                    x.iter()
                        .any(|t| crate::utils::parse_qs_str(t).get("sr").is_some_and(|v| v.iter().any(|s| s == "1")))
                });
                let mime = jstr(fs, "/mimeType").unwrap_or("");
                let (mut ext, mut vcodec, mut acodec, mut dr) = (String::from("mp4"), None, None, None);
                if let Some(m) = mime_re.captures(mime) {
                    ext = mimetype2ext(&m[1]).unwrap_or_else(|| "mp4".into());
                    if let Some(c) = m.get(2) {
                        let (v, a, d) = parse_codecs(c.as_str());
                        vcodec = v;
                        acodec = a;
                        dr = d;
                    }
                }
                if ext == "webm" && vcodec.as_deref() == Some("none") {
                    // audio/webm keeps the webm extension like yt-dlp.
                }
                let single = vcodec.as_deref() == Some("none") || acodec.as_deref() == Some("none");
                let fps = jint(fs, "/fps").filter(|f| *f > 1).map(|f| f as f64);
                let mut note_parts: Vec<Option<String>> = vec![
                    crate::utils::join_nonempty(
                        [
                            (!display_name.is_empty()).then(|| display_name.clone()),
                            (jbool(fs, "/audioTrack/audioIsDefault") == Some(true)).then(|| "(default)".to_owned()),
                        ],
                        " ",
                    ),
                    Some(name.clone()),
                    is_drc.then(|| "DRC".to_owned()),
                    super_res.then(|| "AI-upscaled".to_owned()),
                    jstr(fs, "/projectionType").map(|p| p.replace("RECTANGULAR", "").to_lowercase()),
                    jstr(fs, "/spatialAudioType").map(|s| s.replace("SPATIAL_AUDIO_TYPE_", "").to_lowercase()),
                    damaged.then(|| "DAMAGED".to_owned()),
                ];
                if require_pot && gvs_token.is_none() {
                    note_parts.push(Some("MISSING POT".into()));
                }
                if self.ctx.opts.verbose {
                    note_parts.push(Some(p.client.short_name()));
                }
                let format_id = crate::utils::join_nonempty(
                    [
                        Some(itag.clone()),
                        is_drc.then(|| "drc".to_owned()),
                        (!is_drc && super_res).then(|| "sr".to_owned()),
                    ],
                    "-",
                )
                .unwrap_or_default();
                let is_premium = name.contains("Premium");
                formats.push(Format {
                    format_id,
                    url,
                    ext: ext.clone(),
                    protocol: Protocol::Https,
                    format_note: crate::utils::join_nonempty(note_parts, ", "),
                    width: jint(fs, "/width").map(|w| w as u32),
                    height,
                    fps,
                    vcodec,
                    acodec,
                    tbr,
                    asr: jint(fs, "/audioSampleRate").map(|a| a as u32),
                    audio_channels: jint(fs, "/audioChannels").map(|a| a as u32),
                    filesize: crate::utils::ju64(fs, "/contentLength"),
                    filesize_approx: tbr.zip(fmt_duration).map(|(t, d)| (d * t * 125.0) as u64),
                    container: single.then(|| format!("{ext}_dash")),
                    dynamic_range: dr,
                    language: lang_code,
                    language_preference: Some(lang_pref),
                    quality: Some(q(&quality) - if is_drc { 0.5 } else { 0.0 }),
                    preference: if damaged {
                        Some(-10)
                    } else if itag == "17" {
                        Some(-2)
                    } else {
                        None
                    },
                    source_preference: Some(if itag == "22" { -5 } else { -1 } + if is_premium { 100 } else { 0 }),
                    http_chunk_size: Some(CHUNK_SIZE),
                    ..Default::default()
                });
                if !itag.is_empty() {
                    itag_protos.entry(itag.clone()).or_default().insert("https");
                }
                stream_ids.insert(sid);
            }

            // HLS manifest (live streams, and some clients' muxed formats).
            let needs_live = live == Some(LiveStatus::PostLive);
            let skip_hls = skip_manifests.contains("hls") || (needs_live && skip_bad);
            if let Some(hls) = jstr(&p.pr, "/streamingData/hlsManifestUrl").filter(|_| !skip_hls) {
                let mut hls_url = hls.to_owned();
                let mut ok = true;
                if let Some(n) = manifest_n(hls) {
                    ok = false;
                    if let Some(player) = &p.player_url {
                        if let Some(solved) = self.n_results.lock().unwrap().get(&(player.clone(), n.clone())) {
                            hls_url = hls_url.replace(&format!("/n/{n}"), &format!("/n/{solved}"));
                            ok = true;
                        }
                    }
                }
                let require_pot = gvs_needed(p.client.gvs[2]);
                if let Some(t) = &gvs_token {
                    if let Ok(mut u) = url::Url::parse(&hls_url) {
                        let path = u.path().to_owned();
                        let (base, suffix) =
                            match pot_path_re.captures(&path).map(|c| (c[1].to_owned(), c[2].to_owned())) {
                                Some(x) => x,
                                None => (path.clone(), String::new()),
                            };
                        u.set_path(&format!("{}/pot/{t}{suffix}", base.trim_end_matches('/')));
                        hls_url = u.to_string();
                    }
                }
                if ok && !(require_pot && gvs_token.is_none() && !allow_missing_pot) {
                    match self.ctx.http.get_text(&hls_url).await {
                        Ok(text) => {
                            for mut f in crate::manifest::parse_m3u8_formats(&text, &hls_url, "hls") {
                                let itag = crate::utils::search_regex(&f.url, r"/itag/(\d+)");
                                let Some(itag) = itag else { continue };
                                let protos = itag_protos.entry(itag.clone()).or_default();
                                if protos.contains("hls") {
                                    continue;
                                }
                                f.format_id = if protos.is_empty() { itag.clone() } else { format!("{itag}-hls") };
                                protos.insert("hls");
                                f.quality = itag_quality.get(&itag).map(|qq| q(qq));
                                f.source_preference = Some(
                                    if matches!(client_name, "web_safari" | "web_embedded")
                                        && live != Some(LiveStatus::IsLive)
                                    {
                                        -2
                                    } else {
                                        -1
                                    },
                                );
                                if self.ctx.opts.verbose {
                                    f.format_note = Some(p.client.short_name());
                                }
                                formats.push(f);
                            }
                        }
                        Err(e) => self.ctx.debug(&format!("[youtube] {}: HLS manifest failed: {e}", self.video_id)),
                    }
                }
            }
        }

        // Mark the original audio language, like yt-dlp does in a second pass.
        if let Some(orig) = original_lang {
            for f in &mut formats {
                if f.language.as_deref() == Some(orig.as_str()) && f.has_audio() {
                    f.language_preference = Some(10);
                }
            }
        }
        formats
    }

    // ------------------------------------------------------------ main

    async fn extract(&self) -> Result<Extracted> {
        self.init_cookies();
        let webpage = self.download_webpage().await?;
        let webpage_ytcfg = webpage.as_deref().map(Self::extract_ytcfg).unwrap_or_else(|| json!({}));
        let initial_pr = webpage
            .as_deref()
            .and_then(|w| search_json(w, r"ytInitialPlayerResponse\s*="))
            .filter(|pr| jstr(pr, "/videoDetails/videoId").is_none_or(|id| id == self.video_id));

        let prs = self.player_responses(webpage.as_deref(), &webpage_ytcfg, initial_pr.as_ref()).await?;

        // Metadata sources: all player responses, plus the webpage one.
        let mut meta_sources: Vec<&Value> = Vec::new();
        if let Some(ip) = &initial_pr {
            meta_sources.push(ip);
        }
        meta_sources.extend(prs.iter().map(|p| &p.pr));
        let first_str = |ptr: &str| meta_sources.iter().find_map(|v| jstring(v, ptr));
        let first_bool = |ptr: &str| meta_sources.iter().find_map(|v| jbool(v, ptr));

        if let Some(trailer) =
            first_str("/playabilityStatus/errorScreen/playerLegacyDesktopYpcTrailerRenderer/trailerVideoId")
        {
            return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={trailer}") });
        }

        let is_live = first_bool("/videoDetails/isLive")
            .or_else(|| first_bool("/microformat/playerMicroformatRenderer/liveBroadcastDetails/isLiveNow"));
        let live_content = first_bool("/videoDetails/isLiveContent");
        let live_status = if first_bool("/videoDetails/isPostLiveDvr") == Some(true) {
            Some(LiveStatus::PostLive)
        } else if is_live == Some(true) {
            Some(LiveStatus::IsLive)
        } else if first_bool("/videoDetails/isUpcoming") == Some(true) {
            Some(LiveStatus::IsUpcoming)
        } else if live_content == Some(true) {
            Some(LiveStatus::WasLive)
        } else if is_live == Some(false) || live_content == Some(false) {
            Some(LiveStatus::NotLive)
        } else {
            None
        };
        let duration = first_str("/videoDetails/lengthSeconds")
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| first_str("/microformat/playerMicroformatRenderer/lengthSeconds").and_then(|s| s.parse().ok()))
            .filter(|d| *d > 0.0);

        let formats = self.formats(&prs, live_status, duration).await;

        if formats.is_empty() {
            return Err(self.no_formats_error(&meta_sources, webpage.as_deref()));
        }

        let title = first_str("/videoDetails/title")
            .or_else(|| {
                meta_sources
                    .iter()
                    .find_map(|v| v.pointer("/microformat/playerMicroformatRenderer/title").and_then(yt_text))
            })
            .unwrap_or_else(|| self.video_id.clone());
        let description = first_str("/videoDetails/shortDescription").or_else(|| {
            meta_sources
                .iter()
                .find_map(|v| v.pointer("/microformat/playerMicroformatRenderer/description").and_then(yt_text))
        });
        let channel_id = first_str("/videoDetails/channelId")
            .or_else(|| first_str("/microformat/playerMicroformatRenderer/externalChannelId"));
        let owner_url = first_str("/microformat/playerMicroformatRenderer/ownerProfileUrl");
        let handle = owner_url.as_deref().and_then(|u| crate::utils::search_regex(u, r"/(@[\w.-]+)"));
        let author = first_str("/videoDetails/author")
            .or_else(|| first_str("/microformat/playerMicroformatRenderer/ownerChannelName"));
        let upload = first_str("/microformat/playerMicroformatRenderer/uploadDate")
            .or_else(|| first_str("/microformat/playerMicroformatRenderer/publishDate"));
        let timestamp = upload.as_deref().and_then(parse_iso8601);
        let live_start = first_str("/microformat/playerMicroformatRenderer/liveBroadcastDetails/startTimestamp")
            .as_deref()
            .and_then(parse_iso8601);
        let keywords: Vec<String> = meta_sources
            .iter()
            .find_map(|v| v.pointer("/videoDetails/keywords").and_then(Value::as_array))
            .map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let category = first_str("/microformat/playerMicroformatRenderer/category");
        let family_safe = first_bool("/microformat/playerMicroformatRenderer/isFamilySafe");
        let view_count = first_str("/videoDetails/viewCount")
            .or_else(|| first_str("/microformat/playerMicroformatRenderer/viewCount"))
            .and_then(|v| v.parse().ok());
        let shorts = first_bool("/microformat/playerMicroformatRenderer/isShortsEligible") == Some(true);

        let mut info = MediaInfo {
            id: self.video_id.clone(),
            title,
            webpage_url: format!("https://www.youtube.com/watch?v={}", self.video_id),
            description,
            uploader: author.clone(),
            uploader_id: handle.clone(),
            uploader_url: handle.as_ref().map(|h| format!("https://www.youtube.com/{h}")),
            channel: author,
            channel_url: channel_id.as_ref().map(|c| format!("https://www.youtube.com/channel/{c}")),
            channel_id,
            duration,
            timestamp,
            upload_date: upload.as_deref().and_then(|u| u.get(0..10)).map(|d| d.replace('-', "")),
            release_timestamp: live_start,
            view_count,
            age_limit: Some(if family_safe == Some(false) { 18 } else { 0 }),
            live_status,
            media_type: Some(
                if live_content == Some(true) {
                    "livestream"
                } else if shorts {
                    "short"
                } else {
                    "video"
                }
                .into(),
            ),
            tags: keywords,
            categories: category.into_iter().collect(),
            thumbnails: self.thumbnails(&meta_sources, live_status),
            formats,
            format_sort_fields: [
                "quality", "res", "fps", "hdr:12", "source", "vcodec", "channels", "acodec", "lang", "proto",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            ..Default::default()
        };
        let (subs, auto) = self.subtitles(&prs);
        info.subtitles = subs;
        info.automatic_captions = auto;
        if live_status == Some(LiveStatus::IsUpcoming) {
            return Err(Error::NoFormats("This live event has not started yet".into()));
        }
        Ok(Extracted::Media(Box::new(info)))
    }

    fn no_formats_error(&self, sources: &[&Value], webpage: Option<&str>) -> Error {
        if sources.iter().any(|v| v.pointer("/streamingData/licenseInfos").is_some()) {
            return Error::NoFormats("This video is DRM protected".into());
        }
        let reason = sources
            .iter()
            .find_map(|v| v.pointer("/playabilityStatus/errorScreen/playerErrorMessageRenderer/reason").and_then(yt_text))
            .or_else(|| sources.iter().find_map(|v| jstring(v, "/playabilityStatus/reason")))
            .or_else(|| {
                sources.iter().find_map(|v| {
                    jstring(v, "/playabilityStatus/errorScreen/playerInterstitialRenderer/content/interstitialViewModel/title/content")
                })
            })
            .unwrap_or_default();
        let sub = sources
            .iter()
            .find_map(|v| {
                v.pointer("/playabilityStatus/errorScreen/playerErrorMessageRenderer/subreason").and_then(yt_text)
            })
            .unwrap_or_default();
        if sub.starts_with("The uploader has not made this video available in your country") {
            return Error::GeoRestricted(sub);
        }
        let mut msg = reason.clone();
        if !sub.is_empty() && sub != reason {
            msg = format!("{msg}. {sub}");
        }
        if msg.to_lowercase().contains("sign in") {
            let msg = msg.replace("This helps protect our community. Learn more", "");
            return Error::LoginRequired(format!(
                "{}. Use --cookies to pass the cookies of a logged-in YouTube account",
                msg.trim().trim_end_matches('.')
            ));
        }
        if msg.contains("This content isn't available, try again later") {
            return Error::NoFormats(format!(
                "{}. The current session has been rate-limited by YouTube for up to an hour; wait and add \
                 --sleep-requests between videos",
                msg.trim_end_matches('.')
            ));
        }
        let _ = webpage;
        if msg.is_empty() {
            Error::NoFormats(format!(
                "{}: No video formats found. If a JavaScript runtime is missing, install deno or node",
                self.video_id
            ))
        } else {
            Error::NoFormats(msg)
        }
    }

    fn thumbnails(&self, sources: &[&Value], live: Option<LiveStatus>) -> Vec<Thumbnail> {
        let mut out: Vec<Thumbnail> = Vec::new();
        for v in sources {
            for ptr in
                ["/videoDetails/thumbnail/thumbnails", "/microformat/playerMicroformatRenderer/thumbnail/thumbnails"]
            {
                for t in jarr(v, ptr) {
                    if let Some(url) = jstr(t, "/url") {
                        let url = url.split('?').next().unwrap_or(url).to_owned();
                        out.push(Thumbnail {
                            url,
                            width: jint(t, "/width").map(|w| w as u32),
                            height: jint(t, "/height").map(|h| h as u32),
                            ..Default::default()
                        });
                    }
                }
            }
        }
        let names = [
            "maxresdefault",
            "hq720",
            "sddefault",
            "hqdefault",
            "0",
            "mqdefault",
            "default",
            "sd1",
            "sd2",
            "sd3",
            "hq1",
            "hq2",
            "hq3",
            "mq1",
            "mq2",
            "mq3",
            "1",
            "2",
            "3",
        ];
        let live_sfx = if live == Some(LiveStatus::IsLive) { "_live" } else { "" };
        for name in names {
            for ext in ["webp", "jpg"] {
                let webp = if ext == "webp" { "_webp" } else { "" };
                out.push(Thumbnail {
                    url: format!("https://i.ytimg.com/vi{webp}/{}/{name}{live_sfx}.{ext}", self.video_id),
                    id: Some(name.into()),
                    ..Default::default()
                });
            }
        }
        let n = names.len();
        for t in &mut out {
            let i = names.iter().position(|nm| t.url.contains(&format!("/{}/{nm}", self.video_id))).unwrap_or(n);
            t.preference = Some(if t.url.contains(".webp") { 0 } else { -1 } - 2 * i as i32);
        }
        let mut seen = HashSet::new();
        out.retain(|t| seen.insert(t.url.clone()));
        out.sort_by_key(|t| t.preference.unwrap_or(0));
        out
    }

    fn subtitles(&self, prs: &[PlayerResponse]) -> (BTreeMap<String, Vec<Subtitle>>, BTreeMap<String, Vec<Subtitle>>) {
        let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
        let mut auto: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
        for p in prs {
            for track in jarr(&p.pr, "/captions/playerCaptionsTracklistRenderer/captionTracks") {
                let Some(base) = jstr(track, "/baseUrl") else { continue };
                let qs = parse_qs(&crate::utils::proto_relative(base));
                // Tracks behind a PO token experiment cannot be downloaded as-is.
                if qs.get("exp").is_some_and(|e| e.iter().any(|x| x == "xpe" || x == "xpv")) {
                    continue;
                }
                let lang = jstr(track, "/vssId")
                    .map(|v| v.trim_start_matches('.').replace('.', "-"))
                    .filter(|s| !s.is_empty())
                    .or_else(|| jstring(track, "/languageCode"));
                let Some(lang) = lang else { continue };
                let name = track.get("name").and_then(yt_text);
                let is_asr = jstr(track, "/kind") == Some("asr");
                let (target, key) =
                    if is_asr { (&mut auto, lang.trim_start_matches("a-").to_owned()) } else { (&mut subs, lang) };
                if target.contains_key(&key) {
                    continue;
                }
                let base =
                    if base.starts_with('/') { format!("https://www.youtube.com{base}") } else { base.to_owned() };
                let list = SUBTITLE_FORMATS
                    .iter()
                    .map(|fmt| Subtitle {
                        url: update_url_query(&base, &[("fmt", fmt)]),
                        ext: (*fmt).into(),
                        name: name.clone(),
                    })
                    .collect();
                target.insert(key, list);
            }
        }
        (subs, auto)
    }
}

/// All stream entries (`formats` + `adaptiveFormats`) of a player response.
fn stream_list(pr: &Value) -> Vec<&Value> {
    let mut v: Vec<&Value> = jarr(pr, "/streamingData/formats").iter().collect();
    v.extend(jarr(pr, "/streamingData/adaptiveFormats"));
    v
}

/// (url, encrypted signature) of a stream entry.
fn stream_url(fs: &Value) -> (Option<String>, Option<String>) {
    if let Some(u) = jstr(fs, "/url") {
        return (Some(u.to_owned()), None);
    }
    let Some(sc) = jstr(fs, "/signatureCipher") else { return (None, None) };
    let q = crate::utils::parse_qs_str(sc);
    (qs_first(&q, "url"), qs_first(&q, "s"))
}

/// The `n` challenge inside a manifest URL path (`.../n/XXXX/...`).
fn manifest_n(url: &str) -> Option<String> {
    let path = url::Url::parse(url).ok()?.path().to_owned();
    crate::utils::search_regex(&path, r"/n/([^/]+)/")
}

/// Extract a YouTube video.
pub async fn extract(ctx: &Context, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| Error::UnsupportedUrl(url.to_owned()))?;
    let has_list =
        parse_qs(&if url.contains("://") { url.to_owned() } else { format!("https://{url}") }).contains_key("list");
    if has_list {
        ctx.to_screen(IE, Some(&id), "Downloading just the video (playlists are not supported yet)");
    }
    let yt = Yt {
        ctx,
        video_id: id,
        player_js: Mutex::new(HashMap::new()),
        sts: Mutex::new(HashMap::new()),
        n_results: Mutex::new(HashMap::new()),
        sig_specs: Mutex::new(HashMap::new()),
    };
    yt.extract().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        for (u, id) in [
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ", "dQw4w9WgXcQ"),
            ("https://youtu.be/dQw4w9WgXcQ?t=1", "dQw4w9WgXcQ"),
            ("youtube.com/shorts/dQw4w9WgXcQ", "dQw4w9WgXcQ"),
            ("https://m.youtube.com/watch?feature=share&v=dQw4w9WgXcQ", "dQw4w9WgXcQ"),
            ("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=RD", "dQw4w9WgXcQ"),
            ("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ", "dQw4w9WgXcQ"),
            ("https://www.youtube.com/live/dQw4w9WgXcQ", "dQw4w9WgXcQ"),
            ("dQw4w9WgXcQ", "dQw4w9WgXcQ"),
        ] {
            assert_eq!(video_id(u).as_deref(), Some(id), "{u}");
        }
        assert!(video_id("https://www.youtube.com/@channel").is_none());
        assert!(video_id("https://example.com/watch?v=dQw4w9WgXcQ").is_none());
    }

    #[test]
    fn player_variants() {
        assert_eq!(variant_of_path("player_ias.vflset/en_US/base.js"), Some(("", "main")));
        assert_eq!(variant_of_path("player_ias.vflset/de_DE/base.js"), Some(("", "main")));
        assert_eq!(variant_of_path("tv-player-ias-tcl.vflset/tv-player-ias-tcl.js"), Some(("001", "tv_tcl")));
        assert_eq!(default_variant("001", "75013312"), Some("tv_tcl"));
        assert_eq!(default_variant("", "abcdef12"), Some("tv"));
    }

    #[test]
    fn client_short_names() {
        assert_eq!(client("tv_samsung").unwrap().short_name(), "TV-S");
        assert_eq!(client("web").unwrap().short_name(), "WEB");
    }
}
