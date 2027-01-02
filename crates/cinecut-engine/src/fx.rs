//! What drawings and effects read, and what the engine keeps for them between calls.
//!
//! - Files: the text of a drawing template or a pack, and pictures (PNG, JPEG), read through
//!   `FsPolicy` within limits that name themselves.
//! - [`Shelf`]: one `cinecut_effects::Library` of fonts, pictures and LUTs, kept between calls.
//!   A file is loaded under the reference of the file the project recorded, as it is on disk
//!   now: one that changed since (`IMAGE_CHANGED`, `FONT_CHANGED`: drawn as it is now) is loaded
//!   again.
//! - [`Compiled`]: definitions compiled once, by content.
//! - `inspect q=effects`.

use crate::cache::STILL_VERSION;
use crate::fs::FsPolicy;
use crate::host::MAX_LUT_FILE;
use crate::{Engine, InspectReq, Reply, page};
use cinecut_effects::{Composer, Library, Planes, Rect, limits};
use cinecut_lang::fx::{Bound, Effect, Files, FxError, Place, font_ref, image_ref};
use cinecut_media::probe;
use cinecut_model::effect::EffectDef;
use cinecut_model::fx::{ImageFile, LutFile};
use cinecut_model::plan::{Paint, PreparedStill};
use cinecut_model::project::{PlacedKind, fnv1a64};
use cinecut_model::text::FontFile;
use cinecut_model::time::Time;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Largest picture file a drawing or an effect reads.
pub const MAX_IMAGE_FILE: u64 = 32 << 20;
/// Files a [`Shelf`] holds before it starts again with only what is asked for.
const SHELF_FILES: usize = 256;
/// Compiled definitions kept before the table starts again.
const COMPILED: usize = 1_024;
/// Clips and drawings named per effect in the list of `inspect q=effects`.
const USES_SHOWN: usize = 6;

fn extension(p: &Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// `load()` of a drawing says how one gets into the film.
pub fn refuse_drawing(path: &str) -> Result<(), String> {
    match extension(Path::new(path)).as_str() {
        "svg" => Err(format!(
            "'{path}' is a drawing; load() takes video, sound and pictures: draw(\"{path}\", dur=3s)"
        )),
        _ => Ok(()),
    }
}

/// At most `max` bytes of the file (one more tells that it is longer).
fn read_at_most(p: &Path, path: &str, max: u64) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(p)
        .map_err(|e| format!("cannot read '{path}': {e}"))?
        .len();
    let too_big = || format!("'{path}' is larger than {} bytes", max);
    if len > max {
        return Err(too_big());
    }
    let mut bytes = Vec::with_capacity(len as usize);
    std::fs::File::open(p)
        .and_then(|f| f.take(max + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("cannot read '{path}': {e}"))?;
    if bytes.len() as u64 > max {
        return Err(too_big());
    }
    Ok(bytes)
}

/// The text of a drawing template (`what` "an SVG file", extensions `["svg"]`) or a pack of
/// effects: allowed by the policy, with one of `extensions`, at most `max` bytes, UTF-8. `path` is
/// relative to the project folder or absolute.
pub fn read_text(
    fs: &FsPolicy,
    base: &Path,
    path: &str,
    max: usize,
    extensions: &[&str],
    what: &str,
) -> Result<String, String> {
    let p = fs.input(base, path)?;
    if !extensions.contains(&extension(&p).as_str()) {
        let list: Vec<String> = extensions.iter().map(|e| format!(".{e}")).collect();
        return Err(format!("'{path}' is not {what} ({})", list.join(" or ")));
    }
    let bytes = read_at_most(&p, path, max as u64)?;
    String::from_utf8(bytes).map_err(|e| format!("'{path}' is not UTF-8 text: {e}"))
}

/// [`read_image`], and with a media backend any picture file `load()` takes: a PNG or JPEG
/// file drawings take as it is is recorded as before (its pixels and fingerprint do not change)
/// when its stored pixels are the picture (`StillInfo::as_stored`: upright, sRGB values); any
/// other (turned, of another colour profile, HEIC, larger, ...) by its upright size, drawn from a
/// copy prepared upright in sRGB ([`Shelf::with_pictures`]). Only headers are read here.
pub fn read_picture(
    fs: &FsPolicy,
    base: &Path,
    path: &str,
    backend: Option<&cinecut_media::Backend>,
    cancel: &cinecut_media::CancelToken,
) -> Result<ImageFile, String> {
    let p = fs.input(base, path)?;
    if !cinecut_media::still::is_still(&p) {
        return Err(format!(
            "'{path}' is not a picture drawings show ({})",
            cinecut_media::still::STILL_EXTENSIONS
                .iter()
                .map(|e| format!(".{e}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let plain = read_image(fs, base, path);
    let as_it_is = ["png", "jpg", "jpeg"].contains(&extension(&p).as_str());
    let Some(backend) = backend else {
        return if as_it_is {
            plain
        } else {
            Err(format!(
                "'{path}': without FFmpeg drawings show only PNG and JPEG pictures (.png, .jpg or .jpeg)"
            ))
        };
    };
    if let Ok(f) = &plain {
        return match cinecut_media::still::info(backend, Path::new(&f.path), cancel) {
            Ok(info) if !info.as_stored => Ok(ImageFile {
                width: info.width,
                height: info.height,
                prepared: true,
                ..f.clone()
            }),
            _ => plain,
        };
    }
    match cinecut_media::still::info(backend, &p, cancel) {
        Ok(info) => Ok(ImageFile {
            fingerprint: probe::fingerprint(&p).map_err(|e| e.to_string())?,
            path: p.to_string_lossy().into_owned(),
            width: info.width,
            height: info.height,
            prepared: false,
        }),
        // A PNG or JPEG file that cannot be read either: what drawings found wrong with it.
        Err(_) if as_it_is => plain,
        Err(e) => Err(format!("'{path}': {e}")),
    }
}

/// A picture a drawing or an effect shows: PNG or JPEG, allowed by the policy, at most
/// [`MAX_IMAGE_FILE`] bytes and the pixels `cinecut_effects::image_size` accepts. Its canonical
/// path, fingerprint and size.
pub fn read_image(fs: &FsPolicy, base: &Path, path: &str) -> Result<ImageFile, String> {
    let p = fs.input(base, path)?;
    if !["png", "jpg", "jpeg"].contains(&extension(&p).as_str()) {
        return Err(format!(
            "'{path}' is not a PNG or JPEG picture (.png, .jpg or .jpeg)"
        ));
    }
    let bytes = read_at_most(&p, path, MAX_IMAGE_FILE).map_err(|e| {
        if e.ends_with(" bytes") {
            format!(
                "'{path}' is larger than {} MB; drawings take picture files of at most {} MB",
                MAX_IMAGE_FILE >> 20,
                MAX_IMAGE_FILE >> 20
            )
        } else {
            e
        }
    })?;
    let (width, height) =
        cinecut_effects::image_size(&bytes).map_err(|e| format!("'{path}': {e}"))?;
    Ok(ImageFile {
        fingerprint: probe::fingerprint(&p).map_err(|e| e.to_string())?,
        path: p.to_string_lossy().into_owned(),
        width,
        height,
        prepared: false,
    })
}

/// The pixels drawings show of a picture file they do not take as it is (turned, larger than
/// `limits::IMAGE_PIXELS`, HEIC, ...): a PNG of it upright and within those limits, prepared once
/// into the cache (`still::prepare`) and found again by the file's fingerprint `fp`.
fn prepared_image(
    backend: &cinecut_media::Backend,
    cache: &crate::cache::Cache,
    path: &Path,
    fp: &str,
    cancel: &cinecut_media::CancelToken,
) -> Result<Vec<u8>, String> {
    let within = (4096, 4096);
    let file = cache.still_file(fp, within)?;
    if !file.is_file() {
        cinecut_media::still::prepare(backend, path, Some(within), &file, cancel)
            .map_err(|e| format!("cannot prepare it for drawings: {e}"))?;
        cache.trim_stills(crate::STILL_CACHE_BYTES);
    } else {
        crate::cache::touch(&file);
    }
    // Its rows, barely compressed, may take more than a file drawings take as it is.
    let most = limits::IMAGE_PIXELS * 4 + (1 << 20);
    read_at_most(&file, &file.to_string_lossy(), most)
}

/// A file a library holds, by the reference drawings use for it.
enum Want<'a> {
    Image(&'a ImageFile),
    Font(&'a FontFile),
    Lut(&'a LutFile),
}

impl Want<'_> {
    fn reference(&self) -> String {
        match self {
            Want::Image(f) => image_ref(f),
            Want::Font(f) => font_ref(f),
            // The library finds a LUT by the fingerprint the project recorded.
            Want::Lut(f) => format!("lut:{}", f.fingerprint),
        }
    }

    fn path(&self) -> &str {
        match self {
            Want::Image(f) => &f.path,
            Want::Font(f) => &f.path,
            Want::Lut(f) => &f.path,
        }
    }

    fn what(&self) -> &'static str {
        match self {
            Want::Image(_) => "image",
            Want::Font(_) => "font",
            Want::Lut(_) => "LUT",
        }
    }
}

/// The fonts and pictures of drawings and effects, kept between calls. Each file is loaded under
/// the reference of the file the project recorded, as it is on disk now. A clone shares the
/// library; the first to load more then starts its own.
#[derive(Debug, Clone)]
pub struct Shelf {
    lib: Arc<Library>,
    /// Reference → fingerprint of the bytes loaded under it.
    loaded: HashMap<String, String>,
    /// Reads pictures drawings could not take as they are (turned, large, HEIC and the other
    /// formats `load()` takes) from a copy prepared by FFmpeg.
    pictures: Option<(cinecut_media::Backend, crate::cache::Cache)>,
    /// Stops such a preparation: the token of the call that loads ([`Shelf::cancel_with`]).
    cancel: cinecut_media::CancelToken,
}

impl Default for Shelf {
    fn default() -> Self {
        Shelf::new()
    }
}

impl Shelf {
    pub fn new() -> Shelf {
        Shelf {
            lib: Arc::new(Library::new()),
            loaded: HashMap::new(),
            pictures: None,
            cancel: cinecut_media::CancelToken::new(),
        }
    }

    /// Preparations of pictures stop when `cancel` is cancelled; `None` gives the shelf a token of
    /// its own again (a call sets its token before it loads and takes it back after).
    pub fn cancel_with(&mut self, cancel: Option<&cinecut_media::CancelToken>) {
        self.cancel = cancel.cloned().unwrap_or_default();
    }

    /// A shelf that reads any picture file FFmpeg reads (`still::prepare`), not only the PNG
    /// and JPEG files drawings take as they are.
    pub fn with_pictures(backend: cinecut_media::Backend, cache: crate::cache::Cache) -> Shelf {
        Shelf {
            pictures: Some((backend, cache)),
            ..Shelf::new()
        }
    }

    /// Files it holds besides the bundled fonts.
    pub fn len(&self) -> usize {
        self.loaded.len()
    }

    pub fn is_empty(&self) -> bool {
        self.loaded.is_empty()
    }

    /// The library, with every file of `images` and `fonts` loaded as it is now. A file is read
    /// only when it is new to the library or changed on disk since it was loaded. Paths go
    /// through the policy again (a project file may have been edited by hand).
    pub fn load(
        &mut self,
        fs: &FsPolicy,
        base: &Path,
        images: &[ImageFile],
        fonts: &[FontFile],
        luts: &[LutFile],
    ) -> Result<Arc<Library>, String> {
        let wants: Vec<Want> = (images.iter().map(Want::Image))
            .chain(fonts.iter().map(Want::Font))
            .chain(luts.iter().map(Want::Lut))
            .collect();
        let mut now: Vec<(PathBuf, String)> = Vec::with_capacity(wants.len());
        for w in &wants {
            let p = fs
                .input(base, w.path())
                .map_err(|e| format!("{} file '{}': {e}", w.what(), w.path()))?;
            let fp = probe::fingerprint(&p)
                .map_err(|e| format!("{} file '{}' is missing: {e}", w.what(), w.path()))?;
            now.push((p, fp));
        }
        let stale = |loaded: &HashMap<String, String>| -> Vec<usize> {
            (0..wants.len())
                .filter(|&i| loaded.get(&wants[i].reference()) != Some(&now[i].1))
                .collect()
        };
        let mut todo = stale(&self.loaded);
        if todo.is_empty() {
            return Ok(Arc::clone(&self.lib));
        }
        // A library still drawing elsewhere, or a full one, is replaced by one with only these.
        if Arc::get_mut(&mut self.lib).is_none() || self.loaded.len() + todo.len() > SHELF_FILES {
            self.lib = Arc::new(Library::new());
            self.loaded.clear();
            todo = stale(&self.loaded);
        }
        let Some(lib) = Arc::get_mut(&mut self.lib) else {
            return Err("the library of drawings is in use".into());
        };
        for i in todo {
            let (p, fp) = &now[i];
            let w = &wants[i];
            let added = match w {
                // A file whose stored pixels are not the picture is drawn from a copy.
                Want::Image(f) if f.prepared && self.pictures.is_some() => match &self.pictures {
                    Some((backend, cache)) => prepared_image(backend, cache, p, fp, &self.cancel)
                        .and_then(|bytes| lib.add_image(f, bytes)),
                    None => Err(String::new()),
                },
                Want::Image(f) => match read_at_most(p, &f.path, MAX_IMAGE_FILE)
                    .and_then(|bytes| lib.add_image(f, bytes))
                {
                    // Drawings take the file as it is, as they always did; others from a copy.
                    Ok(()) => Ok(()),
                    Err(e) => match &self.pictures {
                        Some((backend, cache)) => {
                            prepared_image(backend, cache, p, fp, &self.cancel)
                                .and_then(|bytes| lib.add_image(f, bytes))
                                .map_err(|p| format!("{e}; {p}"))
                        }
                        None => Err(e),
                    },
                },
                Want::Font(f) => read_at_most(p, &f.path, limits::FONT_BYTES as u64)
                    .and_then(|bytes| lib.add_font(f, bytes)),
                Want::Lut(f) => read_at_most(p, &f.path, MAX_LUT_FILE)
                    .and_then(|bytes| {
                        String::from_utf8(bytes)
                            .map_err(|_| format!("'{}' is not a .cube LUT (not text)", f.path))
                    })
                    .and_then(|text| lib.add_lut(f, &text)),
            };
            if let Err(e) = added {
                // The library may hold part of it; it is not trusted again.
                self.loaded.remove(&w.reference());
                return Err(e);
            }
            self.loaded.insert(w.reference(), fp.clone());
        }
        Ok(Arc::clone(&self.lib))
    }

    /// Everything that would fail when drawing frame `at` of `bound`, without drawing, with the
    /// files it uses loaded first (`cinecut_effects::check`): the pictures and fonts it may use
    /// (`Bound::files`) and the LUTs of its definition (`Bound::luts`).
    pub fn check_frame(
        &mut self,
        fs: &FsPolicy,
        base: &Path,
        bound: &Bound,
        at: Time,
    ) -> Result<(), FxError> {
        let (images, fonts) = bound.files();
        let lib = self
            .load(fs, base, &images, &fonts, bound.luts())
            .map_err(|m| FxError::new(Place::default(), m))?;
        cinecut_effects::check(bound, &lib, at)
    }
}

/// The paints of a render made ready to draw: their pictures, fonts and LUTs loaded in one library,
/// as they are on disk now, and for each paint the key of its pictures.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub library: Arc<Library>,
    /// `Paint::key` → the key of its pictures.
    keys: HashMap<String, String>,
}

impl Prepared {
    /// The key of the pictures of `paint`, for caches: its own key, the renderer's version (and
    /// `cinecut_effects::LOOKS_VERSION` where it bakes a look or a LUT), and the current fingerprint of every file it draws with that changed since it was chosen (a
    /// changed picture is drawn as it is now and never reuses a picture of the old one). `None`
    /// for a paint that was not prepared.
    pub fn key(&self, paint: &Paint) -> Option<&str> {
        self.keys.get(&paint.key()).map(String::as_str)
    }
}

/// The painters of a render over cinecut-effects: a `Composer` per paint and size, over the
/// library its paints were prepared with.
pub struct FxPainters {
    prepared: Prepared,
    /// The picture files of the render prepared for it, by the path of the picture
    /// (`RenderPlan::stills`): a clip of one is painted from it.
    stills: BTreeMap<String, PreparedStill>,
}

impl FxPainters {
    pub fn new(prepared: Prepared, stills: BTreeMap<String, PreparedStill>) -> FxPainters {
        FxPainters { prepared, stills }
    }

    /// The key of the pictures of `paint` (`Prepared::key`); one that was not prepared gets a
    /// key no picture has. A clip of a picture file is painted from the file prepared for it.
    pub fn key(&self, paint: &Paint) -> String {
        let photo = match self.photo(paint) {
            Some(st) => format!("-photo{}-{}x{}", STILL_VERSION, st.size.0, st.size.1),
            None => String::new(),
        };
        match self.prepared.key(paint) {
            Some(k) => format!("fx-{k}{photo}"),
            None => format!("unprepared-{}", fnv1a64(paint.key().as_bytes())),
        }
    }

    /// The prepared file of the picture a clip of a picture file shows.
    fn photo(&self, paint: &Paint) -> Option<&PreparedStill> {
        let input = paint.inputs.first().filter(|i| i.picture.still > 0)?;
        let key = cinecut_model::plan::still_key(&input.path, input.picture.still);
        self.stills.get(&key)
    }
}

impl cinecut_media::Painters for FxPainters {
    fn painter(
        &self,
        paint: &Paint,
        size: (u32, u32),
        alpha: bool,
    ) -> Result<Box<dyn cinecut_media::Painter + '_>, String> {
        let library = Arc::clone(&self.prepared.library);
        let mut composer = Composer::new(paint, library, size, alpha).map_err(|e| fx_text(&e))?;
        if let Some(st) = self.photo(paint) {
            let data = std::fs::read(&st.file)
                .map_err(|e| format!("the prepared picture {}: {e}", st.file.display()))?;
            let canvas = cinecut_effects::still_canvas(&data)?;
            composer = composer
                .with_photo(paint, canvas)
                .map_err(|e| fx_text(&e))?;
        }
        Ok(Box::new(FxPainter(composer)))
    }

    fn key(&self, paint: &Paint) -> String {
        FxPainters::key(self, paint)
    }
}

struct FxPainter(Composer);

impl cinecut_media::Painter for FxPainter {
    fn paint(
        &self,
        n: i64,
        picture: Option<cinecut_media::Picture>,
        shown: &[cinecut_media::Picture],
        out: &mut [u8],
    ) -> Result<(), String> {
        let shown: Vec<_> = shown.iter().map(|p| effects_picture(*p)).collect();
        (self.0)
            .paint_with(n, picture.map(effects_picture), &shown, out)
            .map_err(|e| fx_text(&e))
    }
}

/// An error of a paint as text: with its place when it has one (a fault of a drawing as a
/// whole has none).
fn fx_text(e: &FxError) -> String {
    if e.place.span.line == 0 {
        e.message.clone()
    } else {
        e.to_string()
    }
}

/// A picture as media hands it, as the effects take it.
fn effects_picture(p: cinecut_media::Picture) -> cinecut_effects::Picture {
    cinecut_effects::Picture {
        planes: Planes {
            w: p.w,
            h: p.h,
            data: p.yuv,
            alpha: p.alpha,
        },
        inside: Rect {
            x: p.inside.x,
            y: p.inside.y,
            w: p.inside.w,
            h: p.inside.h,
        },
    }
}

/// Whether the painter bakes a look or a LUT into the pictures of `paint` (a drawn source's look,
/// `lut(…)` in its effects, the same in the clips they show).
fn bakes_looks(paint: &Paint) -> bool {
    paint.look.is_some()
        || !paint.files().luts.is_empty()
        || paint.clips.iter().any(|c| bakes_looks(&c.paint))
}

impl Shelf {
    /// Loads the files of `paints` (see `Paint::files`) and keys their pictures. Every file
    /// must exist: a missing one is an error here, as in lint.
    pub fn prepare<'p>(
        &mut self,
        fs: &FsPolicy,
        base: &Path,
        paints: impl IntoIterator<Item = &'p Paint>,
    ) -> Result<Prepared, String> {
        let mut images: Vec<ImageFile> = Vec::new();
        let mut fonts: Vec<FontFile> = Vec::new();
        let mut luts: Vec<LutFile> = Vec::new();
        let mut now: HashMap<String, String> = HashMap::new();
        let mut current = |path: &str, what: &str| -> Result<String, String> {
            if let Some(fp) = now.get(path) {
                return Ok(fp.clone());
            }
            let fp = fs
                .input(base, path)
                .and_then(|p| probe::fingerprint(&p).map_err(|e| e.to_string()))
                .map_err(|e| format!("{what} file '{path}' is missing: {e}"))?;
            now.insert(path.to_string(), fp.clone());
            Ok(fp)
        };
        let mut keys = HashMap::new();
        for paint in paints {
            let files = paint.files();
            let mut changed: Vec<(&str, String)> = Vec::new();
            let recorded = (files
                .images
                .iter()
                .map(|f| (&f.path, &f.fingerprint, "image")))
            .chain(
                files
                    .fonts
                    .iter()
                    .map(|f| (&f.path, &f.fingerprint, "font")),
            )
            .chain(files.luts.iter().map(|f| (&f.path, &f.fingerprint, "LUT")));
            for (path, fingerprint, what) in recorded {
                let fp = current(path, what)?;
                if &fp != fingerprint {
                    changed.push((fingerprint.as_str(), fp));
                }
            }
            changed.sort();
            let own = paint.key();
            let mut key = json!([own, cinecut_effects::RENDERER_VERSION, changed]);
            if bakes_looks(paint)
                && let Some(k) = key.as_array_mut()
            {
                k.push(json!({ "looks": cinecut_effects::LOOKS_VERSION }));
            }
            keys.insert(own, format!("{:016x}", fnv1a64(key.to_string().as_bytes())));
            for f in files.images {
                if !images.contains(&f) {
                    images.push(f);
                }
            }
            for f in files.fonts {
                if !fonts.contains(&f) {
                    fonts.push(f);
                }
            }
            for f in files.luts {
                if !luts.contains(&f) {
                    luts.push(f);
                }
            }
        }
        let library = self.load(fs, base, &images, &fonts, &luts)?;
        Ok(Prepared { library, keys })
    }
}

/// Definitions compiled once, by their content (source and stored files).
#[derive(Debug, Clone, Default)]
pub struct Compiled {
    map: HashMap<u64, Result<Effect, FxError>>,
}

impl Compiled {
    /// The compiled definition, or why it does not compile.
    pub fn effect(&mut self, def: &EffectDef) -> Result<Effect, FxError> {
        let key = fnv1a64(serde_json::to_string(def).unwrap_or_default().as_bytes());
        if let Some(r) = self.map.get(&key) {
            return r.clone();
        }
        let files = Files {
            drawings: &def.drawings,
            images: &def.images,
            fonts: &def.fonts,
            luts: &def.luts,
        };
        let r = Effect::compile(&def.source, &files);
        if self.map.len() >= COMPILED {
            self.map.clear();
        }
        self.map.insert(key, r.clone());
        r
    }
}

/// `name(a, b="x")`: the parameters, with defaults as written.
fn signature(name: &str, fx: &Result<Effect, FxError>) -> String {
    match fx {
        Ok(fx) => {
            let params: Vec<String> = (fx.params().iter())
                .map(|p| match &p.default {
                    Some(d) => format!("{}={d}", p.name),
                    None => p.name.clone(),
                })
                .collect();
            format!("{name}({})", params.join(", "))
        }
        Err(e) => format!("{name}: does not compile ({e})"),
    }
}

/// `a, b, c +4 more`.
fn some(ids: &[&str], max: usize) -> String {
    let mut t = ids[..ids.len().min(max)].join(", ");
    if ids.len() > max {
        t.push_str(&format!(" +{} more", ids.len() - max));
    }
    t
}

impl Engine {
    /// `inspect q=effects`: every definition with its parameters and uses; with `id=` one
    /// definition with its source and files.
    pub(crate) fn inspect_effects(&mut self, req: &InspectReq) -> Reply {
        let p = Arc::clone(self.session.project());
        // Transitions on V1 by their clips, "a -> b".
        let layout = p.layout();
        let uses = |name: &str| -> (Vec<&str>, Vec<&str>, Vec<String>) {
            let clips = (p.clips.values())
                .filter(|c| c.fx.iter().any(|u| u.effect == name))
                .map(|c| c.id.as_str())
                .collect();
            let drawings = (p.assets.values())
                .filter(|a| a.drawing.as_deref().and_then(|d| d.effect()) == Some(name))
                .map(|a| a.id.as_str())
                .collect();
            let transitions = (layout.iter())
                .filter_map(|x| match &x.kind {
                    PlacedKind::Transition {
                        from,
                        to,
                        effect: Some(u),
                        ..
                    } if u.effect == name => Some(format!("{from} -> {to}")),
                    _ => None,
                })
                .collect();
            (clips, drawings, transitions)
        };
        let uses_text = |fx: &Result<Effect, FxError>,
                         clips: &[&str],
                         drawings: &[&str],
                         transitions: &[String]| {
            let kind = match fx {
                Ok(fx) if fx.is_transition() => "a transition",
                Ok(fx) if fx.uses_picture() => "on clips",
                Ok(_) => "a drawing",
                Err(_) => "",
            };
            let mut used: Vec<String> = Vec::new();
            if !clips.is_empty() {
                used.push(some(clips, USES_SHOWN));
            }
            if !drawings.is_empty() {
                used.push(format!("drawn as {}", some(drawings, USES_SHOWN)));
            }
            if !transitions.is_empty() {
                let names: Vec<&str> = transitions.iter().map(String::as_str).collect();
                used.push(some(&names, USES_SHOWN));
            }
            let used = if used.is_empty() {
                "unused".to_string()
            } else {
                used.join("; ")
            };
            if kind.is_empty() {
                used
            } else {
                format!("{kind}: {used}")
            }
        };
        if let Some(id) = req.id.as_deref() {
            if let (None, Some(f)) = (p.effects.get(id), p.follows.get(id)) {
                let mut t = crate::follow::lines(&p, id, f).join("\n");
                let boxes: Vec<String> = (f.boxes.iter())
                    .map(|b| {
                        let [x, y, w, h] = b.rect.map(|v| v.to_string());
                        format!("{} ({x}, {y}, {w}, {h})", b.at.short())
                    })
                    .collect();
                t.push_str(&format!("\nboxes: {}", boxes.join("; ")));
                return Reply::ok(t).with_data(crate::follow::data(id, f));
            }
            let Some(def) = p.effects.get(id) else {
                let list = |keys: Vec<&String>| {
                    let names: Vec<&str> = keys.into_iter().map(String::as_str).collect();
                    if names.is_empty() {
                        "none".to_string()
                    } else {
                        names.join(", ")
                    }
                };
                let effects = list(p.effects.keys().collect());
                return Reply::err(if p.follows.is_empty() {
                    format!("ERR no effect '{id}' (effects: {effects})")
                } else {
                    format!(
                        "ERR no effect or follow '{id}' (effects: {effects}; follows: {})",
                        list(p.follows.keys().collect())
                    )
                });
            };
            let fx = self.compiled.effect(def);
            let (clips, drawings, transitions) = uses(id);
            let mut t = format!(
                "{} — {}",
                signature(id, &fx),
                uses_text(&fx, &clips, &drawings, &transitions)
            );
            let mut files: Vec<String> = (def.drawings.iter())
                .map(|(k, s)| format!("drawing {k} ({} bytes, kept in the project)", s.len()))
                .collect();
            files.extend(
                def.images
                    .iter()
                    .map(|(k, f)| format!("image {k} = {}", f.path)),
            );
            files.extend(
                (def.fonts.iter()).map(|(k, f)| format!("font {k} = {} ({})", f.path, f.name)),
            );
            files.extend(
                def.luts
                    .iter()
                    .map(|(k, f)| format!("lut {k} = {}", f.path)),
            );
            if !files.is_empty() {
                t.push_str(&format!("\nfiles: {}", files.join("; ")));
            }
            t.push_str(&format!("\nsource:\n{}", def.source));
            let params: Vec<serde_json::Value> = match &fx {
                Ok(fx) => (fx.params().iter())
                    .map(|p| json!({ "name": p.name, "default": p.default }))
                    .collect(),
                Err(_) => Vec::new(),
            };
            let data = json!({
                "effect": id,
                "params": params,
                "error": fx.as_ref().err().map(|e| e.to_string()),
                "clips": clips,
                "drawings": drawings,
                "transitions": transitions,
                "source": def.source,
                "drawing_files": def.drawings,
            });
            return Reply::ok(t).with_data(data);
        }
        let limit = req.limit.unwrap_or(50).clamp(1, 500);
        let offset = req.offset.unwrap_or(0);
        let mut lines = Vec::new();
        for (name, def) in p.effects.iter().skip(offset).take(limit) {
            let fx = self.compiled.effect(def);
            let (clips, drawings, transitions) = uses(name);
            lines.push(format!(
                "{} — {}",
                signature(name, &fx),
                uses_text(&fx, &clips, &drawings, &transitions)
            ));
        }
        let mut t = page("effects", p.effects.len(), offset, lines);
        if !p.effects.is_empty() {
            t.push_str("\n(id=NAME shows a definition's source)");
        }
        if p.follows.is_empty() {
            return Reply::ok(t);
        }
        t.push_str(&format!("\nfollows: {}", p.follows.len()));
        for (name, f) in &p.follows {
            for (i, l) in crate::follow::lines(&p, name, f).iter().enumerate() {
                t.push_str(if i == 0 { "\n" } else { "\n  " });
                t.push_str(l);
            }
        }
        t.push_str("\n(id=NAME shows a follow's boxes)");
        let data: Vec<serde_json::Value> = (p.follows.iter())
            .map(|(name, f)| crate::follow::data(name, f))
            .collect();
        Reply::ok(t).with_data(json!({ "follows": data }))
    }
}
