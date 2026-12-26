//! Fonts loaded on demand (docs/technology.md, section 3.2): the page starts
//! with a Latin font only. When text needs characters no loaded font has,
//! GPUI reports them; the subsets of the manifest that cover them are fetched
//! from this origin, checked against their SHA-384 hashes, and added to the
//! text system, and the windows are drawn again. The subset of the
//! interface's messages in its language is loaded as soon as it is chosen,
//! and so are the subsets of the languages' own names, which the language
//! switch shows on every screen. The shell draws no text until these are
//! added, or for at most [`FIRST_PAINT_WAIT`], so that the first frame does
//! not show missing glyphs.
//!
//! GPUI draws SVG with fonts of its own, which the page cannot add to, so the
//! text of a plugin's drawing is turned into outlines with the same fonts
//! before it is drawn (`outline_text`).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use futures::channel::oneshot;
use futures::future::LocalBoxFuture;

use gpui_kit::{App, Global, Subscription};
use js_sys::{ArrayBuffer, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::i18n::Language;
use crate::web::fonts_manifest::Fonts;

/// Where the subsets are served, by file name.
const PATH: &str = "/fonts/web/";

/// How long the first text waits for the subsets loaded at start.
pub const FIRST_PAINT_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// The manifest, as `mix refmd.web_fonts` built it.
const MANIFEST: &str = include_str!(concat!(env!("OUT_DIR"), "/web_fonts.json"));

type LoadedSubset = (String, Arc<Vec<u8>>);

/// The subsets and what is known of them.
#[derive(Default)]
struct State {
    fonts: RefCell<Fonts>,
    /// Who waits for a subset being fetched.
    waiters: RefCell<HashMap<usize, Vec<oneshot::Sender<()>>>>,
    /// The subsets added to the text system, for outlining SVG text.
    faces: RefCell<Vec<Arc<Vec<u8>>>>,
    /// Loaded subset bytes keyed by subset index, for PDF font embedding.
    loaded_bytes: RefCell<HashMap<usize, LoadedSubset>>,
    /// The subsets loaded at start, which the first text waits for.
    at_start: RefCell<Vec<usize>>,
}

struct WebFonts {
    state: Rc<State>,
    _missing: Subscription,
}

impl Global for WebFonts {}

/// Starts loading fonts on demand, and the subset of the interface's
/// messages if the interface is not in English.
pub fn install(cx: &mut App) {
    let state = Rc::new(State {
        fonts: RefCell::new(Fonts::parse(MANIFEST)),
        ..State::default()
    });
    if state.fonts.borrow().is_empty() {
        return;
    }
    let reported = state.clone();
    let missing = cx.on_missing_glyphs(move |missing, cx| {
        let points = missing
            .iter()
            .flat_map(|glyph| glyph.grapheme().chars())
            .map(u32::from);
        let wanted = reported.fonts.borrow_mut().wanted(points);
        load_batch(reported.clone(), wanted, cx);
    });
    cx.set_global(WebFonts {
        state: state.clone(),
        _missing: missing,
    });
    let language = crate::i18n::current();
    let wanted = state.fonts.borrow_mut().wanted_for_language(language.tag());
    state.at_start.borrow_mut().extend(&wanted);
    load_batch(state.clone(), wanted, cx);
    // The language switch shows every language's own name; fetch those subsets
    // asynchronously without blocking first paint for locales whose interface
    // messages need no extra subset (e.g. English).
    let names: String = Language::all()
        .iter()
        .map(|language| language.name())
        .collect();
    let wanted = state
        .fonts
        .borrow_mut()
        .wanted(names.chars().map(u32::from));
    load_batch(state.clone(), wanted, cx);
}

/// Resolves once the subsets loaded at start are added or failed, or after
/// [`FIRST_PAINT_WAIT`], whichever comes first.
pub fn ready(cx: &mut App) -> LocalBoxFuture<'static, ()> {
    let Some(state) = cx
        .try_global::<WebFonts>()
        .map(|global| global.state.clone())
    else {
        return Box::pin(futures::future::ready(()));
    };
    let waits: Vec<oneshot::Receiver<()>> = state
        .at_start
        .borrow()
        .iter()
        .filter(|subset| state.fonts.borrow().is_loading(**subset))
        .map(|subset| {
            let (sender, receiver) = oneshot::channel();
            state
                .waiters
                .borrow_mut()
                .entry(*subset)
                .or_default()
                .push(sender);
            receiver
        })
        .collect();
    if waits.is_empty() {
        return Box::pin(futures::future::ready(()));
    }
    let timer = cx.background_executor().timer(FIRST_PAINT_WAIT);
    Box::pin(async move {
        use futures::FutureExt as _;
        let loaded = futures::future::join_all(waits).map(|_| ());
        futures::future::select(Box::pin(loaded), Box::pin(timer)).await;
    })
}

/// Loads the subset of the interface's messages in `language`.
pub fn interface_language_changed(language: Language, cx: &mut App) {
    let Some(state) = cx
        .try_global::<WebFonts>()
        .map(|global| global.state.clone())
    else {
        return;
    };
    let wanted = state.fonts.borrow_mut().wanted_for_language(language.tag());
    load_batch(state, wanted, cx);
}

/// Non-blockingly prefetches any missing web font subsets covering non-ASCII
/// characters in `text`, batching all fetches into a single font-database
/// update so scrolling onto CJK or other non-Latin blocks never stalls a 60fps
/// frame.
pub fn prefetch(text: &str, cx: &mut App) {
    let Some(state) = cx
        .try_global::<WebFonts>()
        .map(|global| global.state.clone())
    else {
        return;
    };
    if !state.fonts.borrow().has_absent() || text.is_ascii() {
        return;
    }
    let wanted = state
        .fonts
        .borrow_mut()
        .wanted(text.chars().filter(|&c| c > '\x7f').map(u32::from));
    load_batch(state, wanted, cx);
}

/// Ensures the web font subsets covering `text` are loaded, then returns the
/// `(filename, bytes)` pairs of only the subsets referenced by `text`.
pub fn subset_faces_for_text(
    text: &str,
    cx: &mut App,
) -> LocalBoxFuture<'static, Vec<(String, Vec<u8>)>> {
    let Some(state) = cx
        .try_global::<WebFonts>()
        .map(|global| global.state.clone())
    else {
        return Box::pin(futures::future::ready(Vec::new()));
    };
    let points: Vec<u32> = text.chars().map(u32::from).collect();
    let wait = ensure(text, cx);
    Box::pin(async move {
        wait.await;
        let mut seen = std::collections::BTreeSet::new();
        {
            let fonts = state.fonts.borrow();
            for point in points {
                if let Some(subset) = fonts.subset_of(point) {
                    seen.insert(subset);
                }
            }
        }
        let loaded = state.loaded_bytes.borrow();
        seen.into_iter()
            .filter_map(|subset| {
                loaded
                    .get(&subset)
                    .map(|(file, bytes)| (file.clone(), bytes.as_ref().clone()))
            })
            .collect()
    })
}
/// Loads the subsets that cover `text`, and resolves once they are added or
/// failed.
pub fn ensure(text: &str, cx: &mut App) -> LocalBoxFuture<'static, ()> {
    let Some(state) = cx
        .try_global::<WebFonts>()
        .map(|global| global.state.clone())
    else {
        return Box::pin(futures::future::ready(()));
    };
    let points: Vec<u32> = text.chars().map(u32::from).collect();
    let wanted = state.fonts.borrow_mut().wanted(points.iter().copied());
    load_batch(state.clone(), wanted, cx);
    let waits: Vec<oneshot::Receiver<()>> = state
        .fonts
        .borrow()
        .loading(points)
        .into_iter()
        .map(|subset| {
            let (sender, receiver) = oneshot::channel();
            state
                .waiters
                .borrow_mut()
                .entry(subset)
                .or_default()
                .push(sender);
            receiver
        })
        .collect();
    Box::pin(async move {
        for wait in waits {
            let _ = wait.await;
        }
    })
}

thread_local! {
    /// The font database for outlining, and how many subsets it holds.
    static OUTLINE_FONTS: RefCell<(usize, Arc<usvg::fontdb::Database>)> =
        RefCell::new((usize::MAX, Arc::default()));
}

/// The SVG with the text of its `<text>` elements turned into outlines with
/// the bundled font and the subsets loaded so far, or as it is if it cannot
/// be read.
pub fn outline_text(svg: &str, cx: &App) -> String {
    let faces = cx
        .try_global::<WebFonts>()
        .map(|global| global.state.faces.borrow().clone())
        .unwrap_or_default();
    let fontdb = OUTLINE_FONTS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.0 != faces.len() {
            let mut db = usvg::fontdb::Database::new();
            db.load_font_source(usvg::fontdb::Source::Binary(Arc::new(crate::LATIN_FONT)));
            for face in &faces {
                db.load_font_source(usvg::fontdb::Source::Binary(face.clone()));
            }
            db.set_sans_serif_family("IBM Plex Sans");
            db.set_serif_family("IBM Plex Sans");
            *cache = (faces.len(), Arc::new(db));
        }
        cache.1.clone()
    });
    let options = usvg::Options {
        fontdb,
        ..Default::default()
    };
    match usvg::Tree::from_str(svg, &options) {
        Ok(tree) => tree.to_string(&usvg::WriteOptions::default()),
        Err(_) => svg.to_owned(),
    }
}

/// Fetches a batch of subsets concurrently, verifies each SHA-384 hash, and
/// registers all fetched subsets in a single `late_fonts::add` +
/// `cx.refresh_windows()` pass to avoid repeated font-database rebuilds.
fn load_batch(state: Rc<State>, subsets: Vec<usize>, cx: &mut App) {
    if subsets.is_empty() {
        return;
    }
    let specs: Vec<(usize, String, String)> = {
        let fonts = state.fonts.borrow();
        subsets
            .into_iter()
            .map(|subset| {
                let (file, sha384) = fonts.source(subset);
                (subset, file.to_owned(), sha384.to_owned())
            })
            .collect()
    };
    cx.spawn(async move |cx| {
        let fetched =
            futures::future::join_all(specs.into_iter().map(|(subset, file, sha384)| async move {
                let result = fetch_verified(&format!("{PATH}{file}"), &sha384).await;
                (subset, file, result)
            }))
            .await;
        cx.update(|cx| {
            let mut ready: Vec<(usize, String, Vec<u8>)> = Vec::new();
            for (subset, file, result) in fetched {
                match result {
                    Ok(bytes) => ready.push((subset, file, bytes)),
                    Err(error) => {
                        mark_subset_finished(&state, subset, false);
                        web_sys::console::warn_1(
                            &format!("couldn't load the font subset {file}: {error}").into(),
                        );
                    }
                }
            }
            if ready.is_empty() {
                return;
            }
            let batch_cows: Vec<Cow<'static, [u8]>> = ready
                .iter()
                .map(|(_, _, bytes)| Cow::Owned(bytes.clone()))
                .collect();
            let mut any_added = false;
            match crate::shared::late_fonts::add(batch_cows, cx) {
                Ok(()) => {
                    any_added = true;
                    for (subset, file, bytes) in ready {
                        record_subset_loaded(&state, subset, file, bytes);
                    }
                }
                Err(_) => {
                    // Fall back to registering subsets individually so a single
                    // invalid file does not prevent valid subsets from loading.
                    for (subset, file, bytes) in ready {
                        match crate::shared::late_fonts::add(vec![Cow::Owned(bytes.clone())], cx) {
                            Ok(()) => {
                                any_added = true;
                                record_subset_loaded(&state, subset, file, bytes);
                            }
                            Err(error) => {
                                mark_subset_finished(&state, subset, false);
                                web_sys::console::warn_1(
                                    &format!("couldn't load the font subset {file}: {error}")
                                        .into(),
                                );
                            }
                        }
                    }
                }
            }
            if any_added {
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

fn mark_subset_finished(state: &State, subset: usize, added: bool) {
    state.fonts.borrow_mut().finished(subset, added);
    for waiter in state
        .waiters
        .borrow_mut()
        .remove(&subset)
        .unwrap_or_default()
    {
        let _ = waiter.send(());
    }
}

fn record_subset_loaded(state: &State, subset: usize, file: String, bytes: Vec<u8>) {
    let shared = Arc::new(bytes);
    state
        .loaded_bytes
        .borrow_mut()
        .insert(subset, (file, shared.clone()));
    state.faces.borrow_mut().push(shared);
    mark_subset_finished(state, subset, true);
}

/// Fetches a file from this origin and checks it against its SHA-384 hash,
/// given in hexadecimal.
pub async fn fetch_verified(path: &str, sha384: &str) -> Result<Vec<u8>, String> {
    let window = web_sys::window().ok_or("no window")?;
    let timeout = super::browser::FetchTimeout::new(&window, super::browser::FETCH_TIMEOUT_MS)
        .map_err(|error| format!("{error:?}"))?;
    let init = web_sys::RequestInit::new();
    init.set_signal(Some(timeout.signal()));
    let response: web_sys::Response = JsFuture::from(window.fetch_with_str_and_init(path, &init))
        .await
        .map_err(|error| format!("{error:?}"))?
        .dyn_into()
        .map_err(|_| "not a response")?;
    if !response.ok() {
        return Err(format!("status {}", response.status()));
    }
    let buffer: ArrayBuffer = JsFuture::from(
        response
            .array_buffer()
            .map_err(|error| format!("{error:?}"))?,
    )
    .await
    .map_err(|error| format!("{error:?}"))?
    .dyn_into()
    .map_err(|_| "not a buffer")?;
    let subtle = window
        .crypto()
        .map_err(|error| format!("{error:?}"))?
        .subtle();
    let digest: ArrayBuffer = JsFuture::from(
        subtle
            .digest_with_str_and_buffer_source("SHA-384", &buffer)
            .map_err(|error| format!("{error:?}"))?,
    )
    .await
    .map_err(|error| format!("{error:?}"))?
    .dyn_into()
    .map_err(|_| "not a digest")?;
    let digest: String = Uint8Array::new(&digest)
        .to_vec()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if digest != sha384 {
        return Err("its hash does not match the manifest".to_owned());
    }
    Ok(Uint8Array::new(&buffer).to_vec())
}
