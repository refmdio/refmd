//! Importing files the user picks in the browser, and exporting as a ZIP
//! archive to download. The files go to and come from the engine worker.

use std::rc::Rc;

use refmd_web_api::{Call, Reply as Answer, TransferFile};

use super::{Transport, WebBackend};
use crate::shared::transfer::{ExportReport, ImportReport, Transfer};
use crate::shared::{ItemId, Reply};

impl<T: Transport> Transfer for WebBackend<T> {
    fn set_import_progress(&self, sink: Option<crate::shared::transfer::ImportProgressSink>) {
        *self.import_progress.borrow_mut() = sink;
    }

    fn import(
        self: Rc<Self>,
        workspace: ItemId,
        parent: Option<ItemId>,
        _window: &mut gpui_kit::Window,
        _cx: &mut gpui_kit::App,
    ) -> Reply<Option<ImportReport>> {
        Box::pin(async move {
            let Some(files) = picker::pick_folder().await? else {
                return Ok(None);
            };
            let total = files.len();
            let first = files.first().map(|f| f.path.join("/"));
            if let Some(sink) = self.import_progress.borrow().as_ref() {
                let _ = sink.unbounded_send(crate::shared::transfer::ImportProgress {
                    completed: 0,
                    total,
                    current_file: first,
                });
            }
            let plugin_exts: std::collections::BTreeSet<String> = self
                .plugins
                .borrow()
                .as_ref()
                .map(|host| {
                    crate::shared::plugins::processing::import_formats(host)
                        .into_iter()
                        .flat_map(|proc| match proc.kind {
                            crate::shared::plugins::ProcessorKind::Import { extensions } => {
                                extensions
                            }
                            _ => Vec::new(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut engine_files = Vec::new();
            let mut other_files = Vec::new();
            let mut skipped_large = Vec::new();
            for file in files {
                let name = file.path.last().cloned().unwrap_or_default();
                let ext = name
                    .rsplit_once('.')
                    .filter(|(stem, _)| !stem.is_empty())
                    .map(|(_, ext)| ext.to_ascii_lowercase());
                let is_plugin_import = ext.as_deref().is_some_and(|e| plugin_exts.contains(e));
                if is_plugin_import {
                    if let Some(bytes) = file.bytes() {
                        if bytes.len() > crate::shared::plugins::processing::MAX_CONTENT {
                            skipped_large.push((name, "larger than 64 MiB".into()));
                        } else {
                            other_files.push((name, bytes));
                        }
                    } else {
                        skipped_large.push((name, "invalid file encoding".into()));
                    }
                } else {
                    engine_files.push(file);
                }
            }
            if engine_files.is_empty() {
                return Ok(Some(ImportReport {
                    documents: 0,
                    folders: 0,
                    attachments: 0,
                    skipped: skipped_large,
                    other_files,
                }));
            }
            let call = Call::ImportFiles {
                workspace: workspace.encode(),
                parent: parent.map(|parent| parent.encode()),
                files: engine_files,
            };
            let answer = self.ask(call, |answer| match answer {
                Answer::Imported {
                    documents,
                    folders,
                    attachments,
                    skipped,
                } => Some(ImportReport {
                    documents: documents as usize,
                    folders: folders as usize,
                    attachments: attachments as usize,
                    skipped,
                    other_files: Vec::new(),
                }),
                _ => None,
            });
            let mut report = answer.await?;
            report.skipped.extend(skipped_large);
            report.other_files = other_files;
            Ok(Some(report))
        })
    }

    fn import_zip(
        self: Rc<Self>,
        workspace: ItemId,
        parent: Option<ItemId>,
        _window: &mut gpui_kit::Window,
        _cx: &mut gpui_kit::App,
    ) -> Reply<Option<ImportReport>> {
        Box::pin(async move {
            let Some((name, bytes)) = picker::pick_zip().await? else {
                return Ok(None);
            };
            if let Some(sink) = self.import_progress.borrow().as_ref() {
                let _ = sink.unbounded_send(crate::shared::transfer::ImportProgress {
                    completed: 0,
                    total: 1,
                    current_file: Some(name.clone()),
                });
            }
            let call = Call::ImportFiles {
                workspace: workspace.encode(),
                parent: parent.map(|parent| parent.encode()),
                files: vec![TransferFile::new(vec![name], &bytes)],
            };
            let answer = self.ask(call, |answer| match answer {
                Answer::Imported {
                    documents,
                    folders,
                    attachments,
                    skipped,
                } => Some(ImportReport {
                    documents: documents as usize,
                    folders: folders as usize,
                    attachments: attachments as usize,
                    skipped,
                    other_files: Vec::new(),
                }),
                _ => None,
            });
            answer.await.map(Some)
        })
    }

    fn export(
        self: Rc<Self>,
        workspace: ItemId,
        root: Option<ItemId>,
        name: String,
        _window: &mut gpui_kit::Window,
        _cx: &mut gpui_kit::App,
    ) -> Reply<Option<ExportReport>> {
        let call = Call::ExportTree {
            workspace: workspace.encode(),
            root: root.map(|root| root.encode()),
        };
        let answer = self.ask(call, |answer| match answer {
            Answer::Exported {
                files,
                skipped,
                missing_attachments,
            } => Some((files, skipped, missing_attachments)),
            _ => None,
        });
        Box::pin(async move {
            let (files, skipped, missing) = answer.await?;
            let entries = files
                .iter()
                .map(|file| {
                    file.bytes()
                        .map(|bytes| (file.path.join("/"), bytes))
                        .ok_or_else(|| crate::i18n::tr("web.unexpected").to_string())
                })
                .collect::<Result<Vec<_>, String>>()?;
            let archive = super::zip::archive(&entries)?;
            let file_name = format!("{}.zip", export_name(&name));
            picker::download(&file_name, &archive)?;
            Ok(Some(ExportReport {
                files: entries.len(),
                destination: crate::i18n::tr("transfer.download").to_string(),
                skipped: skipped as usize,
                missing_attachments: missing as usize,
            }))
        })
    }
}

/// A file name valid on every platform, as the engine makes for exports.
fn export_name(title: &str) -> String {
    let name: String = title
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    let name = name.trim().trim_end_matches('.').to_owned();
    if name.is_empty() {
        "Export".into()
    } else {
        name
    }
}

/// Choosing files and downloading, through the browser.
#[cfg(target_arch = "wasm32")]
pub(crate) mod picker {
    use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast as _, JsValue};
    use wasm_bindgen_futures::JsFuture;

    use super::TransferFile;

    /// Upper safety bound for a single file read in the browser; the actual
    /// server-configured attachment limit (`REFMD_MAX_ATTACHMENT_MB`) is
    /// enforced by the engine worker.
    const MAX_FILE: f64 = 1024.0 * 1024.0 * 1024.0;

    fn get(target: &JsValue, name: &str) -> Result<JsValue, String> {
        Reflect::get(target, &JsValue::from_str(name)).map_err(error)
    }

    fn set(target: &JsValue, name: &str, value: &JsValue) -> Result<(), String> {
        Reflect::set(target, &JsValue::from_str(name), value)
            .map(|_| ())
            .map_err(error)
    }

    fn call(target: &JsValue, method: &str, arguments: &[JsValue]) -> Result<JsValue, String> {
        let function: Function = get(target, method)?.dyn_into().map_err(error)?;
        let arguments: Array = arguments.iter().collect();
        Reflect::apply(&function, target, &arguments).map_err(error)
    }

    fn error(value: JsValue) -> String {
        value
            .as_string()
            .or_else(|| get(&value, "message").ok()?.as_string())
            .unwrap_or_else(|| "The browser refused.".to_owned())
    }

    /// Lets the user pick a folder, such as a folder of notes, and reads its
    /// files; `None` when the user cancels.
    pub async fn pick_folder() -> Result<Option<Vec<TransferFile>>, String> {
        let document = get(&js_sys::global(), "document")?;
        let input = call(&document, "createElement", &[JsValue::from_str("input")])?;
        set(&input, "type", &JsValue::from_str("file"))?;
        set(&input, "multiple", &JsValue::TRUE)?;
        set(&input, "webkitdirectory", &JsValue::TRUE)?;
        // Resolves when files are chosen, or the picker is closed.
        let chosen = Promise::new(&mut |resolve, _| {
            for event in ["change", "cancel"] {
                let resolve = resolve.clone();
                let listener = Closure::once_into_js(move || {
                    resolve.call0(&JsValue::NULL).ok();
                });
                call(
                    &input,
                    "addEventListener",
                    &[JsValue::from_str(event), listener],
                )
                .ok();
            }
        });
        call(&input, "click", &[])?;
        JsFuture::from(chosen).await.map_err(error)?;
        let list = get(&input, "files")?;
        let count = get(&list, "length")?.as_f64().unwrap_or(0.0) as u32;
        if count == 0 {
            return Ok(None);
        }
        let mut files = Vec::new();
        for index in 0..count {
            let file = call(&list, "item", &[JsValue::from(index)])?;
            if get(&file, "size")?.as_f64().unwrap_or(0.0) > MAX_FILE {
                continue;
            }
            let path = get(&file, "webkitRelativePath")?
                .as_string()
                .filter(|path| !path.is_empty())
                .or_else(|| get(&file, "name").ok()?.as_string())
                .unwrap_or_default();
            let buffer = JsFuture::from(Promise::from(call(&file, "arrayBuffer", &[])?))
                .await
                .map_err(error)?;
            let bytes = Uint8Array::new(&buffer).to_vec();
            files.push(TransferFile::new(
                path.split('/').map(str::to_owned).collect(),
                &bytes,
            ));
        }
        Ok(Some(files))
    }

    /// Synchronously triggers a browser `<input type="file">` click (preserving
    /// user activation) and returns a future that resolves to the chosen file's
    /// name and bytes, or `None` when cancelled.
    pub fn start_pick_file(extensions: &[String]) -> crate::shared::plugins::ui::FileReply {
        let setup = (|| -> Result<(JsValue, Promise), String> {
            let document = get(&js_sys::global(), "document")?;
            let input = call(&document, "createElement", &[JsValue::from_str("input")])?;
            set(&input, "type", &JsValue::from_str("file"))?;
            if !extensions.is_empty() {
                let accept = extensions
                    .iter()
                    .map(|ext| {
                        let ext = ext.trim_start_matches('.');
                        format!(".{ext}")
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                set(&input, "accept", &JsValue::from_str(&accept))?;
            }
            let chosen = Promise::new(&mut |resolve, _| {
                for event in ["change", "cancel"] {
                    let resolve = resolve.clone();
                    let listener = Closure::once_into_js(move || {
                        resolve.call0(&JsValue::NULL).ok();
                    });
                    call(
                        &input,
                        "addEventListener",
                        &[JsValue::from_str(event), listener],
                    )
                    .ok();
                }
            });
            call(&input, "click", &[])?;
            Ok((input, chosen))
        })();
        Box::pin(async move {
            let Ok((input, chosen)) = setup else {
                return None;
            };
            if JsFuture::from(chosen).await.is_err() {
                return None;
            }
            let list = get(&input, "files").ok()?;
            if get(&list, "length").ok()?.as_f64().unwrap_or(0.0) < 1.0 {
                return None;
            }
            let file = call(&list, "item", &[JsValue::from(0)]).ok()?;
            if get(&file, "size").ok()?.as_f64().unwrap_or(0.0) > MAX_FILE {
                return None;
            }
            let name = get(&file, "name").ok()?.as_string().unwrap_or_default();
            let buffer = JsFuture::from(Promise::from(call(&file, "arrayBuffer", &[]).ok()?))
                .await
                .ok()?;
            Some((name, Uint8Array::new(&buffer).to_vec()))
        })
    }

    /// Lets the user pick one ZIP archive and reads its name and bytes, or
    /// `None` when the user cancels.
    pub async fn pick_zip() -> Result<Option<(String, Vec<u8>)>, String> {
        const MAX_ZIP: f64 = 256.0 * 1024.0 * 1024.0;
        let document = get(&js_sys::global(), "document")?;
        let input = call(&document, "createElement", &[JsValue::from_str("input")])?;
        set(&input, "type", &JsValue::from_str("file"))?;
        set(&input, "accept", &JsValue::from_str(".zip,application/zip"))?;
        let chosen = Promise::new(&mut |resolve, _| {
            for event in ["change", "cancel"] {
                let resolve = resolve.clone();
                let listener = Closure::once_into_js(move || {
                    resolve.call0(&JsValue::NULL).ok();
                });
                call(
                    &input,
                    "addEventListener",
                    &[JsValue::from_str(event), listener],
                )
                .ok();
            }
        });
        call(&input, "click", &[])?;
        JsFuture::from(chosen).await.map_err(error)?;
        let list = get(&input, "files")?;
        if get(&list, "length")?.as_f64().unwrap_or(0.0) < 1.0 {
            return Ok(None);
        }
        let file = call(&list, "item", &[JsValue::from(0)])?;
        if get(&file, "size")?.as_f64().unwrap_or(0.0) > MAX_ZIP {
            return Err("ZIP archive is larger than 256 MiB".into());
        }
        let name = get(&file, "name")?.as_string().unwrap_or_default();
        let buffer = JsFuture::from(Promise::from(call(&file, "arrayBuffer", &[])?))
            .await
            .map_err(error)?;
        Ok(Some((name, Uint8Array::new(&buffer).to_vec())))
    }

    /// Lets the user pick one file and reads it: its name and contents, or
    /// `None` when the user cancels.
    pub async fn pick_file() -> Result<Option<(String, Vec<u8>)>, String> {
        let document = get(&js_sys::global(), "document")?;
        let input = call(&document, "createElement", &[JsValue::from_str("input")])?;
        set(&input, "type", &JsValue::from_str("file"))?;
        let chosen = Promise::new(&mut |resolve, _| {
            for event in ["change", "cancel"] {
                let resolve = resolve.clone();
                let listener = Closure::once_into_js(move || {
                    resolve.call0(&JsValue::NULL).ok();
                });
                call(
                    &input,
                    "addEventListener",
                    &[JsValue::from_str(event), listener],
                )
                .ok();
            }
        });
        call(&input, "click", &[])?;
        JsFuture::from(chosen).await.map_err(error)?;
        let list = get(&input, "files")?;
        if get(&list, "length")?.as_f64().unwrap_or(0.0) < 1.0 {
            return Ok(None);
        }
        let file = call(&list, "item", &[JsValue::from(0)])?;
        if get(&file, "size")?.as_f64().unwrap_or(0.0) > MAX_FILE {
            return Err(crate::i18n::tr("attach.too_large").to_string());
        }
        let name = get(&file, "name")?.as_string().unwrap_or_default();
        let buffer = JsFuture::from(Promise::from(call(&file, "arrayBuffer", &[])?))
            .await
            .map_err(error)?;
        Ok(Some((name, Uint8Array::new(&buffer).to_vec())))
    }

    /// Offers bytes as a file to download.
    pub fn download(name: &str, bytes: &[u8]) -> Result<(), String> {
        let global = js_sys::global();
        let parts = Array::of1(&Uint8Array::from(bytes));
        let options = Object::new();
        set(&options, "type", &JsValue::from_str("application/zip"))?;
        let blob_class: Function = get(&global, "Blob")?.dyn_into().map_err(error)?;
        let blob = Reflect::construct(&blob_class, &Array::of2(&parts, &options)).map_err(error)?;
        let url_class = get(&global, "URL")?;
        let url = call(&url_class, "createObjectURL", &[blob])?;
        let document = get(&global, "document")?;
        let link = call(&document, "createElement", &[JsValue::from_str("a")])?;
        set(&link, "href", &url)?;
        set(&link, "download", &JsValue::from_str(name))?;
        call(&link, "click", &[])?;
        call(&url_class, "revokeObjectURL", &[url])?;
        Ok(())
    }
}

/// Without a browser, as in tests, nothing is picked or downloaded.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod picker {
    use super::TransferFile;

    pub async fn pick_folder() -> Result<Option<Vec<TransferFile>>, String> {
        Ok(None)
    }

    pub async fn pick_zip() -> Result<Option<(String, Vec<u8>)>, String> {
        Ok(None)
    }

    pub async fn pick_file() -> Result<Option<(String, Vec<u8>)>, String> {
        Ok(None)
    }

    pub fn start_pick_file(_extensions: &[String]) -> crate::shared::plugins::ui::FileReply {
        Box::pin(futures::future::ready(None))
    }

    pub fn download(_name: &str, _bytes: &[u8]) -> Result<(), String> {
        Ok(())
    }
}
