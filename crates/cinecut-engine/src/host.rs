//! The engine's implementation of the language `Host`: guarded imports and indexed analysis.

use crate::cache::Cache;
use crate::fs::FsPolicy;
use crate::fx::{self, Shelf};
use cinecut_lang::TextFile;
use cinecut_lang::fx::{Bound, FxError};
use cinecut_media::{Backend, CancelToken, probe};
use cinecut_model::follow::{Follow, FollowBox};
use cinecut_model::fx::ImageFile;
use cinecut_model::project::Asset;
use cinecut_model::text::{FaceChoice, FontFile};
use cinecut_model::time::Time;
use cinecut_model::transcript::Transcript;
use std::collections::BTreeMap;
use std::path::Path;

/// Largest subtitle file read by `subtitles("…")`.
pub const MAX_SUBTITLE_FILE: u64 = 2 << 20;
/// Largest LUT file read by `lut("…")` (a 65³ `.cube` is about 8 MB).
pub const MAX_LUT_FILE: u64 = 32 << 20;

pub struct EngineHost<'a> {
    pub backend: Option<&'a Backend>,
    pub backend_err: &'a str,
    pub fs: &'a FsPolicy,
    pub base: &'a Path,
    pub cache: &'a Cache,
    pub cancel: &'a CancelToken,
    /// Cache key of the configured transcriber (`None`: no transcripts).
    pub transcript_key: Option<&'a str>,
    /// Fonts and pictures of drawings, kept by the engine between calls.
    pub shelf: &'a mut Shelf,
    /// The follows of the project before this call: a script run whole again (`replace`)
    /// starts without them, and an unchanged definition gets its places back from here.
    pub follows: &'a BTreeMap<String, Follow>,
}

impl EngineHost<'_> {
    /// `crate::sound_key` of `asset`, learning where its sound starts the first time.
    fn sound_key(&self, asset: &Asset) -> &'static str {
        crate::sound_key(crate::sound_after(
            self.backend,
            self.cache,
            asset,
            self.cancel,
        ))
    }
}

/// Probe (or fetch from cache) an input path that already passed the filesystem policy.
pub fn import_path(
    backend: Option<&Backend>,
    backend_err: &str,
    cache: &Cache,
    p: &Path,
    cancel: &CancelToken,
) -> Result<Asset, String> {
    probe::check_extension(p).map_err(|e| {
        format!(
            "{e}, or of a picture ({})",
            cinecut_media::still::STILL_EXTENSIONS.join(", ")
        )
    })?;
    if let Some((fingerprint, media)) = cache.probe_get(p) {
        return Ok(Asset {
            id: String::new(),
            path: p.to_string_lossy().into_owned(),
            fingerprint,
            media,
            drawing: None,
            picture: None,
        });
    }
    let backend = backend.ok_or_else(|| format!("cannot import media: {backend_err}"))?;
    let probed = probe::probe(backend, p, cancel);
    // A chained Ogg is refused with what to do (FFmpeg reports no length for some, which fail).
    if !probed.as_ref().is_ok_and(|m| m.container != "ogg")
        && let Some(why) = probe::chained_ogg(p)
    {
        return Err(format!("cannot read '{}': {why}", p.display()));
    }
    let media = probed.map_err(|e| format!("cannot read '{}': {e}", p.display()))?;
    let fingerprint = probe::fingerprint(p).map_err(|e| e.to_string())?;
    // Where to start reading a source FFmpeg does not seek exactly is learnt with its probe
    // (D57); the engine learns it on first use when this is missing.
    if cinecut_media::entry::needed(&media.container) && cache.entries(&fingerprint).is_none() {
        let e = cinecut_media::entry::scan(backend, p, &media.container, media.size_bytes, cancel)
            .map_err(|e| format!("cannot read the packets of '{}': {e}", p.display()))?;
        cache.put_entries(&fingerprint, &e)?;
    }
    cache.probe_put(p, &fingerprint, &media);
    Ok(Asset {
        id: String::new(),
        path: p.to_string_lossy().into_owned(),
        fingerprint,
        media,
        drawing: None,
        picture: None,
    })
}

/// A picture file (`still::is_still`) at a path that already passed the filesystem policy: what
/// it is (read from its headers, or kept from before while the file keeps its size and time) as
/// an asset, at the default settings' rate (the language gives it the project's).
pub fn import_picture(
    backend: Option<&Backend>,
    backend_err: &str,
    cache: &Cache,
    p: &Path,
    cancel: &CancelToken,
) -> Result<Asset, String> {
    let settings = cinecut_model::project::Settings::default();
    let path = p.to_string_lossy().into_owned();
    if let Some((fingerprint, media)) = cache.probe_get(p)
        && let Some(picture) = cache.picture(&fingerprint)
    {
        return Ok(Asset::picture(
            path,
            fingerprint,
            media.size_bytes,
            picture,
            &settings,
        ));
    }
    let backend = backend.ok_or_else(|| format!("cannot import a picture: {backend_err}"))?;
    let info = cinecut_media::still::info(backend, p, cancel)
        .map_err(|e| format!("cannot read the picture '{}': {e}", p.display()))?;
    let fingerprint = probe::fingerprint(p).map_err(|e| e.to_string())?;
    let size_bytes = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let picture = cinecut_model::project::Picture {
        kind: info.codec,
        width: info.width,
        height: info.height,
        alpha: info.alpha,
        profile: info.profile,
    };
    let asset = Asset::picture(path, fingerprint, size_bytes, picture, &settings);
    if let Some(pic) = &asset.picture {
        // Kept for next time; without the cache it is read again.
        let _ = cache.put_picture(&asset.fingerprint, pic);
        cache.probe_put(p, &asset.fingerprint, &asset.media);
    }
    Ok(asset)
}

impl cinecut_lang::Host for EngineHost<'_> {
    fn import(&mut self, path: &str) -> Result<Asset, String> {
        let p = self.fs.input(self.base, path)?;
        fx::refuse_drawing(path)?;
        if cinecut_media::still::is_still(&p) {
            return import_picture(self.backend, self.backend_err, self.cache, &p, self.cancel);
        }
        import_path(self.backend, self.backend_err, self.cache, &p, self.cancel)
    }

    fn shots(&mut self, asset: &Asset) -> Option<Vec<(Time, Time)>> {
        self.cache
            .video(&asset.fingerprint, crate::analysis_key(asset))
            .map(|v| v.shots.iter().map(|s| (s.start, s.end)).collect())
    }

    fn beats(&mut self, asset: &Asset) -> Option<Vec<Time>> {
        let sound = self.sound_key(asset);
        self.cache.audio(&asset.fingerprint, sound).map(|a| a.beats)
    }

    fn downbeats(&mut self, asset: &Asset) -> Option<Vec<Time>> {
        let sound = self.sound_key(asset);
        (self.cache.audio(&asset.fingerprint, sound)).and_then(|a| a.downbeats())
    }

    fn transcript(&mut self, asset: &Asset) -> Option<Transcript> {
        let sound = self.sound_key(asset);
        self.cache.transcript(
            &asset.fingerprint,
            &crate::transcript_key(self.transcript_key?, asset, sound),
        )
    }

    fn read_subtitles(&mut self, path: &str) -> Result<(String, String), String> {
        let p = self.fs.input(self.base, path)?;
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "srt" && ext != "vtt" {
            return Err(format!("'{path}' is not a subtitle file (.srt or .vtt)"));
        }
        let len = std::fs::metadata(&p).map_err(|e| e.to_string())?.len();
        if len > MAX_SUBTITLE_FILE {
            return Err(format!("'{path}' is larger than {MAX_SUBTITLE_FILE} bytes"));
        }
        let bytes = std::fs::read(&p).map_err(|e| format!("cannot read '{path}': {e}"))?;
        Ok((
            p.to_string_lossy().into_owned(),
            String::from_utf8_lossy(&bytes).into_owned(),
        ))
    }

    fn read_font(&mut self, path: &str, face: Option<&FaceChoice>) -> Result<FontFile, String> {
        let p = self.fs.input(self.base, path)?;
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !["ttf", "otf", "ttc"].contains(&ext.as_str()) {
            return Err(format!("'{path}' is not a font file (.ttf, .otf or .ttc)"));
        }
        let font = cinecut_media::fonts::read(&p, face)?;
        Ok(FontFile {
            fingerprint: probe::fingerprint(&p).map_err(|e| e.to_string())?,
            path: p.to_string_lossy().into_owned(),
            face: font.index(),
            name: font.name().to_string(),
        })
    }

    fn read_lut(&mut self, path: &str) -> Result<(String, String), String> {
        let p = self.fs.input(self.base, path)?;
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "cube" {
            return Err(format!("'{path}' is not a .cube LUT"));
        }
        let len = std::fs::metadata(&p).map_err(|e| e.to_string())?.len();
        if len > MAX_LUT_FILE {
            return Err(format!("'{path}' is larger than {MAX_LUT_FILE} bytes"));
        }
        let text = std::fs::read_to_string(&p).map_err(|e| format!("cannot read '{path}': {e}"))?;
        cinecut_perception::look::parse_cube(&text)
            .map_err(|e| format!("'{path}' is not a usable .cube LUT: {e}"))?;
        let fingerprint = probe::fingerprint(&p).map_err(|e| e.to_string())?;
        Ok((p.to_string_lossy().into_owned(), fingerprint))
    }

    fn read_text(&mut self, path: &str, kind: TextFile) -> Result<String, String> {
        let what = match kind {
            TextFile::Drawing => "an SVG file",
            TextFile::Pack => "a file of effects",
        };
        fx::read_text(
            self.fs,
            self.base,
            path,
            kind.max_bytes(),
            kind.extensions(),
            what,
        )
    }

    fn read_image(&mut self, path: &str) -> Result<ImageFile, String> {
        fx::read_picture(self.fs, self.base, path, self.backend, self.cancel)
    }

    fn follow(
        &mut self,
        name: &str,
        asset: &Asset,
        from: Time,
        to: Time,
        boxes: &[FollowBox],
    ) -> Result<Follow, String> {
        // Kept, not followed again, so the film stays the same also with another tracker
        // version or FFmpeg (D67).
        let kept = self.follows.values().find(|f| {
            (f.asset == asset.id && f.fingerprint == asset.fingerprint)
                && (f.from, f.to) == (from, to)
                && f.boxes == boxes
        });
        if let Some(f) = kept {
            return Ok(f.clone());
        }
        let ask = crate::follow::Ask {
            name: name.to_string(),
            from,
            to,
            boxes: boxes.to_vec(),
        };
        crate::follow::find(
            self.backend,
            self.backend_err,
            self.cache,
            asset,
            &ask,
            self.cancel,
        )
    }

    fn check_frame(&mut self, bound: &Bound, at: Time) -> Result<(), FxError> {
        self.shelf.cancel_with(Some(self.cancel));
        let r = self.shelf.check_frame(self.fs, self.base, bound, at);
        self.shelf.cancel_with(None);
        r
    }
}
