//! Minimal HLS (m3u8 master playlist) and DASH (MPD) parsing.

use std::collections::HashMap;

use quick_xml::Reader;
use quick_xml::events::Event;
use url::Url;

use crate::info::{Format, Protocol};
use crate::utils::parse_codecs;

fn join_url(base: &str, rel: &str) -> String {
    Url::parse(base).and_then(|b| b.join(rel)).map(|u| u.to_string()).unwrap_or_else(|_| rel.to_owned())
}

/// Attributes of an `#EXT-X-...:` line (`KEY=VALUE,KEY="VALUE"`).
fn parse_attrs(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = s;
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().trim_start_matches(',').trim().to_owned();
        rest = &rest[eq + 1..];
        let value;
        if let Some(r) = rest.strip_prefix('"') {
            let end = r.find('"').unwrap_or(r.len());
            value = r[..end].to_owned();
            rest = r.get(end + 1..).unwrap_or("");
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].to_owned();
            rest = &rest[end..];
        }
        rest = rest.trim_start_matches(',');
        out.insert(key, value);
    }
    out
}

/// Formats from an HLS master playlist. A media playlist yields one format.
pub fn parse_m3u8_formats(text: &str, manifest_url: &str, id_prefix: &str) -> Vec<Format> {
    let mut formats = Vec::new();
    if !text.contains("#EXT-X-STREAM-INF") {
        if text.contains("#EXTINF") {
            formats.push(Format {
                format_id: id_prefix.to_owned(),
                url: manifest_url.to_owned(),
                manifest_url: Some(manifest_url.to_owned()),
                ext: "mp4".into(),
                protocol: Protocol::M3u8,
                ..Default::default()
            });
        }
        return formats;
    }
    // Audio renditions (EXT-X-MEDIA) by group id.
    let mut audio_groups: HashMap<String, Vec<HashMap<String, String>>> = HashMap::new();
    for line in text.lines() {
        if let Some(a) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = parse_attrs(a);
            if attrs.get("TYPE").map(String::as_str) == Some("AUDIO") {
                if let Some(g) = attrs.get("GROUP-ID") {
                    audio_groups.entry(g.clone()).or_default().push(attrs);
                }
            }
        }
    }
    let mut pending: Option<HashMap<String, String>> = None;
    for line in text.lines().map(str::trim) {
        if let Some(a) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending = Some(parse_attrs(a));
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(attrs) = pending.take() else { continue };
        let url = join_url(manifest_url, line);
        let tbr = attrs
            .get("AVERAGE-BANDWIDTH")
            .or_else(|| attrs.get("BANDWIDTH"))
            .and_then(|b| b.parse::<f64>().ok())
            .map(|b| b / 1000.0);
        let (width, height) = attrs
            .get("RESOLUTION")
            .and_then(|r| r.split_once('x'))
            .map(|(w, h)| (w.parse().ok(), h.parse().ok()))
            .unwrap_or((None, None));
        let (mut vcodec, mut acodec, dynamic_range) =
            attrs.get("CODECS").map(|c| parse_codecs(c)).unwrap_or((None, None, None));
        // An audio group with its own URI means the video variant itself has no audio.
        let has_separate_audio = attrs
            .get("AUDIO")
            .and_then(|g| audio_groups.get(g))
            .is_some_and(|v| v.iter().any(|m| m.contains_key("URI")));
        if has_separate_audio && vcodec.as_deref() != Some("none") {
            acodec = Some("none".into());
        }
        if vcodec.is_none() && height.is_some() {
            vcodec = None;
        }
        let id = match (height, tbr) {
            (Some(h), _) => format!("{id_prefix}-{h}p"),
            (None, Some(t)) => format!("{id_prefix}-{}", t.round() as u64),
            _ => format!("{id_prefix}-{}", formats.len()),
        };
        formats.push(Format {
            format_id: id,
            url,
            manifest_url: Some(manifest_url.to_owned()),
            ext: "mp4".into(),
            protocol: Protocol::M3u8,
            width,
            height,
            fps: attrs.get("FRAME-RATE").and_then(|f| f.parse().ok()),
            tbr,
            vcodec,
            acodec,
            dynamic_range,
            ..Default::default()
        });
    }
    // Separate audio renditions.
    for (group, renditions) in &audio_groups {
        for m in renditions {
            let Some(uri) = m.get("URI") else { continue };
            let name = m.get("NAME").cloned().unwrap_or_else(|| group.clone());
            formats.push(Format {
                format_id: format!("{id_prefix}-{}", name.replace(' ', "_")),
                url: join_url(manifest_url, uri),
                manifest_url: Some(manifest_url.to_owned()),
                ext: "mp4".into(),
                protocol: Protocol::M3u8,
                vcodec: Some("none".into()),
                acodec: None,
                language: m.get("LANGUAGE").cloned(),
                format_note: Some(name),
                ..Default::default()
            });
        }
    }
    formats
}

/// Formats from a DASH MPD whose representations are single files (`BaseURL`).
/// Segment-template representations are skipped.
pub fn parse_mpd_formats(xml: &str, mpd_url: Option<&str>, id_prefix: &str) -> Vec<Format> {
    #[derive(Default, Clone)]
    struct Ctx {
        mime: Option<String>,
        codecs: Option<String>,
        width: Option<u32>,
        height: Option<u32>,
        fps: Option<f64>,
        asr: Option<u32>,
        lang: Option<String>,
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut out = Vec::new();
    let mut set_ctx = Ctx::default();
    let mut rep: Option<(Ctx, String, Option<f64>)> = None;
    let mut in_base_url = false;
    let mut base_url = String::new();
    let mut base_stack_url = mpd_url.unwrap_or("").to_owned();

    let attr = |e: &quick_xml::events::BytesStart, name: &str| -> Option<String> {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == name)
            .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.into_owned()))
    };
    let fill = |e: &quick_xml::events::BytesStart, mut c: Ctx| -> Ctx {
        if let Some(m) = attr(e, "mimeType") {
            c.mime = Some(m);
        }
        if let Some(m) = attr(e, "codecs") {
            c.codecs = Some(m);
        }
        if let Some(m) = attr(e, "width").and_then(|v| v.parse().ok()) {
            c.width = Some(m);
        }
        if let Some(m) = attr(e, "height").and_then(|v| v.parse().ok()) {
            c.height = Some(m);
        }
        if let Some(fr) = attr(e, "frameRate") {
            c.fps = match fr.split_once('/') {
                Some((a, b)) => a.parse::<f64>().ok().zip(b.parse::<f64>().ok()).map(|(a, b)| a / b.max(1.0)),
                None => fr.parse().ok(),
            };
        }
        if let Some(m) = attr(e, "audioSamplingRate").and_then(|v| v.parse().ok()) {
            c.asr = Some(m);
        }
        if let Some(m) = attr(e, "lang") {
            c.lang = Some(m);
        }
        c
    };

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "AdaptationSet" => set_ctx = fill(&e, Ctx::default()),
                "Representation" => {
                    let c = fill(&e, set_ctx.clone());
                    let id = attr(&e, "id").unwrap_or_default();
                    let bw = attr(&e, "bandwidth").and_then(|b| b.parse::<f64>().ok()).map(|b| b / 1000.0);
                    rep = Some((c, id, bw));
                }
                "BaseURL" => {
                    in_base_url = true;
                    base_url.clear();
                }
                _ => {}
            },
            Ok(Event::Text(t)) if in_base_url => {
                base_url.push_str(&t.xml10_content());
            }
            Ok(Event::GeneralRef(r)) if in_base_url => {
                // Entity references such as &amp; inside BaseURL.
                let name = r.into_inner();
                base_url.push_str(&crate::utils::unescape_html(&format!("&{name};")));
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "BaseURL" => {
                    in_base_url = false;
                    if rep.is_none() {
                        base_stack_url = join_url(&base_stack_url, base_url.trim());
                    }
                }
                "Representation" => {
                    if let Some((c, id, bw)) = rep.take() {
                        if !base_url.trim().is_empty() {
                            let url = if base_stack_url.is_empty() {
                                base_url.trim().to_owned()
                            } else {
                                join_url(&base_stack_url, base_url.trim())
                            };
                            let (mut vcodec, mut acodec, dr) =
                                c.codecs.as_deref().map(parse_codecs).unwrap_or((None, None, None));
                            let mime = c.mime.clone().unwrap_or_default();
                            if mime.starts_with("audio") {
                                vcodec = Some("none".into());
                            } else if mime.starts_with("video") && acodec.is_none() {
                                acodec = Some("none".into());
                            }
                            let ext = match mime.as_str() {
                                "video/mp4" => "mp4",
                                "audio/mp4" => "m4a",
                                "video/webm" | "audio/webm" => "webm",
                                _ => "mp4",
                            };
                            let is_audio = vcodec.as_deref() == Some("none");
                            out.push(Format {
                                format_id: if id_prefix.is_empty() { id } else { format!("{id_prefix}-{id}") },
                                url,
                                manifest_url: mpd_url.map(str::to_owned),
                                ext: ext.into(),
                                protocol: Protocol::Https,
                                width: c.width,
                                height: c.height,
                                fps: c.fps,
                                tbr: bw,
                                abr: if is_audio { bw } else { None },
                                vbr: if is_audio { None } else { bw },
                                asr: c.asr,
                                vcodec,
                                acodec,
                                dynamic_range: dr,
                                language: c.lang,
                                container: Some(format!("{ext}_dash")),
                                ..Default::default()
                            });
                        }
                    }
                    base_url.clear();
                }
                "AdaptationSet" => set_ctx = Ctx::default(),
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m3u8_master() {
        let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1280000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,mp4a.40.2\",FRAME-RATE=30\nhttps://e/itag/95/a.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=640000,RESOLUTION=640x360\nlow.m3u8\n";
        let f = parse_m3u8_formats(text, "https://e/dir/master.m3u8", "hls");
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[0].tbr, Some(1280.0));
        assert_eq!(f[1].url, "https://e/dir/low.m3u8");
    }

    #[test]
    fn mpd_base_url() {
        let xml = r#"<?xml version="1.0"?><MPD><Period><AdaptationSet mimeType="video/mp4">
            <Representation id="v1" bandwidth="800000" codecs="avc1.4d401f" width="720" height="1280" frameRate="30">
              <BaseURL>https://cdn/v.mp4?a=1&amp;b=2</BaseURL></Representation></AdaptationSet>
            <AdaptationSet mimeType="audio/mp4"><Representation id="a1" bandwidth="128000" codecs="mp4a.40.2" audioSamplingRate="44100">
              <BaseURL>https://cdn/a.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#;
        let f = parse_mpd_formats(xml, None, "dash");
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].url, "https://cdn/v.mp4?a=1&b=2");
        assert_eq!(f[0].height, Some(1280));
        assert!(f[1].is_audio_only());
        assert_eq!(f[1].asr, Some(44100));
    }
}
