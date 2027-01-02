//! Flicker of artificial light (`| deflicker()`, D79): measured in the whole source once and
//! kept with its gains in the cache, so every clip, range and part of it gets the same, and given
//! to the plans that read the source.

use crate::cache::Cache;
use crate::{Engine, in_pool};
use cinecut_media::CancelToken;
use cinecut_media::flicker::{self, Found};
use cinecut_model::Project;
use cinecut_model::plan::{Light, RenderPlan, source_picture};
use cinecut_model::project::{Asset, VideoInfo};
use std::path::{Path, PathBuf};

/// Sources measured at once: each run decodes one with its own threads.
const WORKERS: usize = 2;

/// The size of `v`'s frames as they are decoded: turned upright, not stretched.
fn decoded(v: &VideoInfo) -> (u32, u32) {
    match v.rotation.rem_euclid(180) == 90 {
        true => (v.height, v.width),
        false => (v.width, v.height),
    }
}

/// What was measured in `a`, when it was: its flicker, or that it has none.
pub(crate) fn known(cache: &Cache, a: &Asset) -> Option<Option<Found>> {
    let found = cache.light(&a.fingerprint)?;
    // The gains belong to it: without them it is measured again.
    (found.is_none() || cache.light_file(&a.fingerprint).is_file()).then_some(found)
}

impl Engine {
    /// The sources of `plan` whose flicker is taken out and not measured yet, with what that
    /// costs in the unit of `render::cost`.
    /// A file under two paths is one.
    pub(crate) fn light_jobs<'p>(
        &self,
        p: &'p Project,
        plan: &RenderPlan,
    ) -> Vec<(&'p Asset, f64)> {
        let mut seen = std::collections::BTreeSet::new();
        (plan.deflickered().into_iter())
            .filter_map(|path| p.assets.values().find(|a| a.path == path && a.is_footage()))
            .filter(|a| known(&self.cache, a).is_none() && seen.insert(a.fingerprint.as_str()))
            .filter_map(|a| {
                let v = a.media.video.as_ref()?;
                let frames = a.video_duration().as_secs_f64() * v.rate.as_f64();
                let size = (v.width, v.height);
                Some((a, cinecut_media::render::cost::estimate_light(frames, size)))
            })
            .collect()
    }

    /// Measure the sources of `jobs`, two at a time, as the stage "measuring flicker" of
    /// `cancel`'s progress.
    pub(crate) fn measure_lights(
        &self,
        jobs: &[(&Asset, f64)],
        cancel: &CancelToken,
    ) -> Result<(), String> {
        if jobs.is_empty() {
            return Ok(());
        }
        let total: f64 = jobs.iter().map(|j| j.1).sum();
        let progress = cancel.progress().named("measuring flicker");
        progress.start();
        let done = std::sync::Mutex::new(0.0);
        let quiet = cancel.reporting(cinecut_media::process::Progress::default());
        in_pool(jobs, WORKERS, &quiet, |(a, cost)| {
            self.measure_light(a, &quiet)?;
            let mut d = done.lock().unwrap_or_else(|p| p.into_inner());
            *d += cost;
            progress.at(*d / total);
            Ok(())
        })?;
        Ok(())
    }

    fn measure_light(&self, a: &Asset, cancel: &CancelToken) -> Result<Option<Found>, String> {
        if let Some(f) = known(&self.cache, a) {
            return Ok(f);
        }
        let Some(v) = a.media.video.as_ref() else {
            return Ok(None);
        };
        let backend = self.need_backend()?;
        let entries = self.entries_of(a, cancel)?;
        let hw = (backend.caps).analysis_hwaccel(&v.codec, v.pix_fmt.as_deref());
        let found = flicker::measure(
            backend,
            Path::new(&a.path),
            entries.as_deref(),
            &source_picture(a),
            (a.video_duration(), v.rate),
            hw,
            &self.cache.light_file(&a.fingerprint),
            cancel,
        )
        .map_err(|e| format!("cannot measure the flicker of '{}': {e}", a.id))?;
        self.cache.put_light(&a.fingerprint, &found)?;
        Ok(found)
    }

    /// Give `plan` the gains of the sources whose flicker it takes out (`RenderPlan::lights`),
    /// measured now when they were not.
    pub(crate) fn give_lights(
        &self,
        p: &Project,
        plan: &mut RenderPlan,
        cancel: &CancelToken,
    ) -> Result<(), String> {
        let paths: Vec<String> = plan.deflickered().into_iter().map(String::from).collect();
        for path in paths {
            let Some(a) = (p.assets.values()).find(|a| a.path == path && a.is_footage()) else {
                continue;
            };
            let (Some(v), Some(f)) = (a.media.video.as_ref(), self.measure_light(a, cancel)?)
            else {
                continue;
            };
            let light = Light {
                file: self.cache.light_file(&a.fingerprint),
                lift: f.lift,
                size: decoded(v),
                alpha: v.pix_fmt.as_deref().is_some_and(has_alpha),
                picture: source_picture(a),
            };
            plan.lights.insert(path, light);
        }
        Ok(())
    }

    /// The light of `a`'s proxy, which shows the same frames in another size, in BT.709. `Err`
    /// when the proxy cannot stand for the source: one tone-mapped from HDR holds other values
    /// than were measured.
    pub(crate) fn proxy_light(&self, plan: &RenderPlan, a: &Asset) -> Result<Option<Light>, ()> {
        let Some(l) = plan.lights.get(&a.path) else {
            return Ok(None);
        };
        if l.picture.hdr.is_some() {
            return Err(());
        }
        let v = a.media.video.as_ref().ok_or(())?;
        Ok(Some(Light {
            size: cinecut_media::proxy::proxy_size((v.display_width, v.display_height)),
            alpha: false,
            picture: Default::default(),
            ..l.clone()
        }))
    }
}

/// Whether frames of an FFmpeg pixel format have transparency.
fn has_alpha(f: &str) -> bool {
    f.starts_with("yuva")
        || f.starts_with("gbrap")
        || f.starts_with("ya")
        || ["rgba", "argb", "abgr", "bgra", "ayuv"]
            .iter()
            .any(|n| f.starts_with(n))
}

/// What is said of a deflickered source in lint.
pub(crate) fn said(f: &Found) -> String {
    let where_ = match (f.bands < 0.3, f.across) {
        (true, _) => "the whole frame pulses".to_string(),
        (false, false) => "bands roll up or down the frame".to_string(),
        (false, true) => "bands roll across the frame".to_string(),
    };
    format!(
        "{where_} {:.1} times a second by {:.1} %; renders even it out",
        f.hz,
        100.0 * f.depth
    )
}

/// The cache's file of a light beside what it says.
pub(crate) fn files(dir: PathBuf, tag: &str) -> (PathBuf, PathBuf) {
    let name = format!("light-l{}-{tag}", cinecut_model::plan::LIGHT_VERSION);
    (
        dir.join(format!("{name}.json")),
        dir.join(format!("{name}.mkv")),
    )
}
