//! Proxies of heavy sources, built on request (`inspect q=proxy id=`) and cached by content
//! fingerprint: once one exists, analysis, `watch` of the source and previews read it, final
//! renders read the original (`cinecut_media::proxy`).

use crate::{Engine, Reply};
use cinecut_media::CancelToken;
use cinecut_media::proxy::{PROXY_VERSION, make_proxy, proxy_size};
use cinecut_model::Project;
use cinecut_model::entry::Clock;
use cinecut_model::plan::{Paint, RenderPlan, SegmentSource, SourcePicture, source_picture};
use cinecut_model::project::Asset;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A source is heavy — worth a proxy — above 1920x1080 or above 8 bits per sample. A drawing
/// never is: it has no file to decode; nor a picture, which is decoded once and kept prepared.
pub fn is_heavy(a: &Asset) -> bool {
    a.is_footage()
        && a.media.video.as_ref().is_some_and(|v| {
            v.display_width as u64 * v.display_height as u64 > 1920 * 1080
                || v.pix_fmt
                    .as_deref()
                    .is_some_and(|f| f.contains("10") || f.contains("12"))
        })
}

impl Engine {
    fn proxy_file(&self, fingerprint: &str) -> PathBuf {
        self.cache
            .media_path(fingerprint)
            .join(format!("proxy-v{PROXY_VERSION}.mp4"))
    }

    /// The asset's proxy, when it has been built (never for a drawing or a picture).
    pub fn proxy_of(&self, a: &Asset) -> Option<PathBuf> {
        if !a.is_footage() {
            return None;
        }
        let p = self.proxy_file(&a.fingerprint);
        p.is_file().then_some(p)
    }

    /// The clock of the video of `a`'s proxy at `path` (D58), learnt the first time: a proxy that
    /// stands for a source with a coarse time base is timed exactly too.
    pub(crate) fn proxy_clock(
        &self,
        a: &Asset,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<Clock, String> {
        let key = path.to_string_lossy().into_owned();
        let known = (self.clocks.lock().unwrap_or_else(|p| p.into_inner()))
            .get(&key)
            .copied();
        if let Some(c) = known {
            return Ok(c);
        }
        let c = match self.cache.clock(&a.fingerprint, Some(PROXY_VERSION)) {
            Some(c) => c,
            None => {
                let backend = self.need_backend()?;
                let c = cinecut_media::entry::clock(backend, path, cancel)
                    .map_err(|e| {
                        format!("cannot read the time base of the proxy of '{}': {e}", a.id)
                    })?
                    .ok_or_else(|| format!("the proxy of '{}' has no video", a.id))?;
                let _ = self
                    .cache
                    .put_clock(&a.fingerprint, Some(PROXY_VERSION), &c);
                c
            }
        };
        (self.clocks.lock().unwrap_or_else(|p| p.into_inner())).insert(key, c);
        Ok(c)
    }

    /// `inspect q=proxy id=`: build the asset's proxy (or report the one there is).
    pub(crate) fn inspect_proxy(&mut self, id: Option<&str>, cancel: &CancelToken) -> Reply {
        let p = self.project();
        let Some(a) = id.and_then(|id| p.assets.get(id)).cloned() else {
            return Reply::err(format!(
                "ERR proxy needs id=<asset> (assets: {})",
                p.assets.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        };
        if a.is_drawn() {
            return Reply::err(format!(
                "ERR '{}' is a drawing: Cinecut draws it at the size of each render, so it needs no proxy",
                a.id
            ));
        }
        if a.is_picture() {
            return Reply::err(format!(
                "ERR '{}' is a picture: it is decoded once and kept at the size films show it, so it needs no proxy",
                a.id
            ));
        }
        let Some(v) = a.media.video.clone() else {
            return Reply::err(format!("ERR '{}' has no video", a.id));
        };
        let display = (v.display_width, v.display_height);
        let (w, h) = proxy_size(display);
        if let Some(path) = self.proxy_of(&a) {
            return Reply::ok(format!(
                "proxy of '{}' exists ({w}x{h}, {}): watch, analysis and previews use it; exports use the original",
                a.id,
                path.display()
            ));
        }
        let out = self.proxy_file(&a.fingerprint);
        if let Some(dir) = out.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            return Reply::err(format!("ERR cannot create '{}': {e}", dir.display()));
        }
        let backend = match self.need_backend() {
            Ok(b) => b,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        let entries = match self.entries_of(&a, cancel) {
            Ok(e) => e,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        let t0 = std::time::Instant::now();
        let making = cancel.progress().named("making the proxy");
        making.start();
        match make_proxy(
            backend,
            std::path::Path::new(&a.path),
            entries.as_deref(),
            &source_picture(&a),
            display,
            a.media.audio.as_ref(),
            a.video_duration(),
            backend.caps.proxy_hwaccel(&v.codec, v.pix_fmt.as_deref()),
            &out,
            &cancel.reporting(making),
        ) {
            Ok(()) => {
                let mb = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0) as f64 / 1e6;
                Reply::ok(format!(
                    "proxy of '{}' built: {}x{} -> {w}x{h} H.264, {mb:.1} MB in {:.1} s. watch, analysis and previews use it from now on; exports use the original",
                    a.id,
                    display.0,
                    display.1,
                    t0.elapsed().as_secs_f64()
                ))
            }
            Err(e) => Reply::err(format!("ERR proxy of '{}' failed: {e}", a.id)),
        }
    }

    /// Point a preview plan's sources at their proxies (already converted: no picture
    /// conversion left), those of its paints and of the clips they show too: their inputs get
    /// the proxy's size and a fingerprint that says it is a proxy, so that a picture painted from
    /// a proxy has a key of its own and never stands in for one painted from the original.
    /// The proxy of a source the plan times exactly (`RenderPlan::clocks`) is timed exactly too,
    /// on its own clock; when that cannot be learnt, the source is read instead (D58).
    /// Returns how many inputs read a proxy (a shown clip is one of its own).
    pub(crate) fn use_proxies(
        &self,
        p: &Project,
        plan: &mut RenderPlan,
        cancel: &CancelToken,
    ) -> usize {
        let mut clocks: Vec<(String, Clock)> = Vec::new();
        let mut lights = Vec::new();
        let proxies: BTreeMap<&str, PathBuf> = (p.assets.values())
            .filter_map(|a| {
                let proxy = self.proxy_of(a)?;
                if let Some(l) = self.proxy_light(plan, a).ok()? {
                    lights.push((proxy.to_string_lossy().into_owned(), l));
                }
                if plan.clocks.contains_key(&a.path) {
                    let c = self.proxy_clock(a, &proxy, cancel).ok()?;
                    clocks.push((proxy.to_string_lossy().into_owned(), c));
                }
                Some((a.id.as_str(), proxy))
            })
            .collect();
        // The footage of a paint and of the clips it shows; counts the shown clips' (the
        // paint's own footage is the segment's or the overlay's, counted below).
        fn proxied(proxies: &BTreeMap<&str, PathBuf>, paint: &mut Paint, shown: bool) -> usize {
            let mut n = 0;
            for input in &mut paint.inputs {
                if let Some(proxy) = proxies.get(input.asset.as_str()) {
                    input.path = proxy.to_string_lossy().into_owned();
                    input.picture = of_proxy(&input.picture);
                    input.size = proxy_size(input.size);
                    input.fingerprint = format!("proxy-{}:{}", input.size.1, input.fingerprint);
                    n += usize::from(shown);
                }
            }
            for c in &mut paint.clips {
                n += proxied(proxies, &mut c.paint, true);
            }
            n
        }
        let mut n: usize = (plan.paints_mut())
            .map(|paint| proxied(&proxies, paint, false))
            .sum();
        for seg in &mut plan.segments {
            if let SegmentSource::Media {
                asset,
                path,
                picture,
                ..
            } = &mut seg.source
                && let Some(proxy) = proxies.get(asset.as_str())
            {
                *path = proxy.to_string_lossy().into_owned();
                *picture = of_proxy(picture);
                // A transform cuts in pixels of the picture read, as an overlay's crop.
                if let (Some(place), None) = (seg.place.as_deref_mut(), &seg.paint) {
                    place.src_size = proxy_size(place.src_size);
                }
                n += 1;
            }
        }
        for o in &mut plan.overlays {
            let asset = p.clips.get(&o.clip).map(|c| c.asset.as_str());
            if let Some(proxy) = asset.and_then(|a| proxies.get(a)) {
                o.path = proxy.to_string_lossy().into_owned();
                o.picture = of_proxy(&o.picture);
                // The crop is cut in pixels of the picture read: the proxy's. A painted
                // overlay's picture is the frame's size and stays.
                if o.paint.is_none() {
                    o.src_size = proxy_size(o.src_size);
                }
                n += 1;
            }
        }
        plan.clocks.extend(clocks);
        plan.lights.extend(lights);
        n
    }
}

/// What the pictures of a proxy need where those of its source needed `p`: only its light
/// evened out.
fn of_proxy(p: &SourcePicture) -> SourcePicture {
    SourcePicture {
        deflicker: p.deflicker,
        ..SourcePicture::default()
    }
}

#[cfg(test)]
mod tests {
    use crate::fs::FsPolicy;
    use crate::{Config, Engine};
    use cinecut_media::CancelToken;
    use cinecut_model::Project;
    use cinecut_model::effect::{EffectDef, EffectUse};
    use cinecut_model::project::{Asset, Clip, Item, drawn_media};
    use cinecut_model::time::Time;
    use std::collections::BTreeMap;

    #[test]
    fn a_picture_painted_from_a_proxy_has_a_key_of_its_own() {
        let dir = std::env::temp_dir().join(format!("cinecut-proxy-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let e = Engine::new(Config {
            fs: FsPolicy::new(std::slice::from_ref(&dir)).expect("policy"),
            cache_dir: dir.join(".cache"),
            project: None,
            base_dir: dir.clone(),
        })
        .expect("engine");
        let mut p = Project::new("proxies");
        (p.settings.width, p.settings.height) = (3840, 2160);
        let footage = Asset {
            id: "uhd".into(),
            path: dir.join("uhd.mov").to_string_lossy().into_owned(),
            fingerprint: "fp-uhd".into(),
            media: drawn_media(&p.settings, Time::from_secs(10)),
            drawing: None,
            picture: None,
        };
        p.assets.insert("uhd".into(), footage.clone());
        p.effects.insert(
            "soft".into(),
            EffectDef::new("effect soft() {\n  picture | opacity(0.5)\n}"),
        );
        let mut c = Clip::new("c", "uhd", Time::ZERO, Time::from_secs(1));
        c.fx = vec![EffectUse::new("soft", BTreeMap::new())];
        p.clips.insert("c".into(), c);
        p.main_track_mut().items = vec![Item::Clip { clip: "c".into() }];
        let plan = cinecut_model::plan::plan(&p, None).expect("a plan");
        let key = |plan: &cinecut_model::plan::RenderPlan| plan.paints().map(|x| x.key()).next();

        // No proxy: nothing changes.
        let mut same = plan.clone();
        assert_eq!(e.use_proxies(&p, &mut same, &CancelToken::new()), 0);
        assert_eq!(same, plan);

        let proxy = e.proxy_file(&footage.fingerprint);
        std::fs::create_dir_all(proxy.parent().expect("a folder")).expect("cache");
        std::fs::write(&proxy, b"a proxy").expect("proxy");
        let mut from_proxy = plan.clone();
        assert_eq!(e.use_proxies(&p, &mut from_proxy, &CancelToken::new()), 1);
        let input = &from_proxy.paints().next().expect("a paint").inputs[0];
        assert_eq!(input.path, proxy.to_string_lossy());
        assert_eq!(input.size, (1280, 720));
        assert_eq!(input.fingerprint, "proxy-720:fp-uhd");
        assert_ne!(
            key(&from_proxy),
            key(&plan),
            "a picture painted from a proxy never stands in for one from the original"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
