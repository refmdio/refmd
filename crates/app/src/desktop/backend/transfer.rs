//! Desktop filesystem [`Transfer`], [`Audit`], and [`References`] adapters for
//! [`super::Backend`].

use refmd_engine::Id;

use super::{Backend, describe, now};

/// The audit log of a workspace, from the engine.
impl crate::shared::audit::Audit for Backend {
    fn audit_log(
        &self,
        workspace: crate::shared::ItemId,
    ) -> crate::shared::Reply<crate::shared::audit::AuditLog> {
        let result = self
            .engine()
            .audit_rows(Id::from(workspace))
            .map_err(|error| describe(&error));
        Box::pin(futures::future::ready(result))
    }
}

/// Importing from and exporting to the file system.
impl crate::shared::transfer::Transfer for Backend {
    fn import(
        self: std::rc::Rc<Self>,
        workspace: crate::shared::ItemId,
        parent: Option<crate::shared::ItemId>,
        _window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) -> crate::shared::Reply<Option<crate::shared::transfer::ImportReport>> {
        let paths = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some(crate::i18n::tr("transfer.import_prompt")),
        });
        Box::pin(async move {
            let Ok(Ok(Some(paths))) = paths.await else {
                return Ok(None);
            };
            self.import_paths(workspace, parent, paths).await
        })
    }

    fn set_import_progress(&self, sink: Option<crate::shared::transfer::ImportProgressSink>) {
        if let Ok(mut guard) = self.import_progress.lock() {
            *guard = sink;
        }
    }

    fn import_paths(
        self: std::rc::Rc<Self>,
        workspace: crate::shared::ItemId,
        parent: Option<crate::shared::ItemId>,
        paths: Vec<std::path::PathBuf>,
    ) -> crate::shared::Reply<Option<crate::shared::transfer::ImportReport>> {
        use refmd_engine::transfer::disk::DirectorySource;
        self.flush_pending_writes();
        let host: crate::shared::plugins::Host = self.plugins();
        let plugin_exts = crate::shared::transfer::plugin_import_extensions(Some(&host));
        let engine = self.engine.clone();
        let progress = self.import_progress.clone();
        let work = move || -> Result<crate::shared::transfer::ImportReport, String> {
            let emit = |completed: usize, total: usize, current_file: Option<String>| {
                if let Ok(guard) = progress.lock()
                    && let Some(sink) = guard.as_ref()
                {
                    let _ = sink.unbounded_send(crate::shared::transfer::ImportProgress {
                        completed,
                        total,
                        current_file,
                    });
                }
            };
            let mut report = crate::shared::transfer::ImportReport::default();
            let total = paths.len();
            for (idx, path) in paths.into_iter().enumerate() {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_owned();
                emit(idx, total, Some(name.clone()));
                let is_file = std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_file());
                if is_file && refmd_engine::transfer::is_zip(&name) {
                    let bytes = std::fs::read(&path)
                        .map_err(|error| format!("{}: {error}", path.display()))?;
                    let mut source = refmd_engine::transfer::zip::ZipSource::from_bytes(bytes)
                        .map_err(|error| format!("{}: {error}", path.display()))?;
                    let summary = engine
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .import_tree(
                            Id::from(workspace),
                            parent.map(Id::from),
                            &mut source,
                            false,
                            now(),
                        )
                        .map_err(|error| describe(&error))?;
                    report.documents += summary.documents.len();
                    report.folders += summary.folders;
                    report.attachments += summary.attachments;
                    report.skipped.extend(summary.skipped);
                    emit(idx + 1, total, Some(name));
                    continue;
                }
                let other = is_file && !refmd_engine::transfer::is_markdown(&name);
                if other {
                    if !crate::shared::transfer::is_plugin_import_file(&name, &plugin_exts) {
                        report
                            .skipped
                            .push((name.clone(), crate::shared::transfer::UNREAD.into()));
                        emit(idx + 1, total, Some(name));
                        continue;
                    }
                    let size = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
                    if let Err(skip) =
                        crate::shared::transfer::check_plugin_import_size(&name, size)
                    {
                        report.skipped.push(skip);
                        emit(idx + 1, total, Some(name));
                        continue;
                    }
                    match std::fs::read(&path) {
                        Ok(content) => report.other_files.push((name.clone(), content)),
                        Err(error) => report.skipped.push((name.clone(), error.to_string())),
                    }
                    emit(idx + 1, total, Some(name));
                    continue;
                }
                let mut source = DirectorySource::open_named(&path)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                let summary = engine
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .import_tree(
                        Id::from(workspace),
                        parent.map(Id::from),
                        &mut source,
                        false,
                        now(),
                    )
                    .map_err(|error| describe(&error))?;
                report.documents += summary.documents.len();
                report.folders += summary.folders;
                report.attachments += summary.attachments;
                report.skipped.extend(summary.skipped);
                emit(idx + 1, total, Some(name));
            }
            Ok(report)
        };
        #[cfg(test)]
        {
            let result = work();
            if result.is_ok() {
                self.changed();
            }
            Box::pin(futures::future::ready(result.map(Some)))
        }
        #[cfg(not(test))]
        {
            let (tx, rx) = futures::channel::oneshot::channel();
            let spawned = std::thread::Builder::new()
                .name("refmd-import".into())
                .spawn(move || {
                    let _ = tx.send(work());
                });
            Box::pin(async move {
                if let Err(error) = spawned {
                    return Err(error.to_string());
                }
                let report = rx.await.map_err(|_| "import worker stopped".to_owned())??;
                self.changed();
                Ok(Some(report))
            })
        }
    }

    fn export(
        self: std::rc::Rc<Self>,
        workspace: crate::shared::ItemId,
        root: Option<crate::shared::ItemId>,
        name: String,
        _window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) -> crate::shared::Reply<Option<crate::shared::transfer::ExportReport>> {
        use refmd_engine::transfer::{disk, file_name};
        let paths = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(crate::i18n::tr("transfer.export_prompt")),
        });
        Box::pin(async move {
            let Ok(Ok(Some(paths))) = paths.await else {
                return Ok(None);
            };
            let Some(chosen) = paths.into_iter().next() else {
                return Ok(None);
            };
            let export = self
                .engine()
                .export_tree(Id::from(workspace), root.map(Id::from))
                .map_err(|error| describe(&error))?;
            // A new directory named after what is exported, so that the
            // files do not mix with what is already there.
            let base = file_name(&name);
            let mut destination = chosen.join(&base);
            let mut counter = 2;
            while std::fs::symlink_metadata(&destination).is_ok() {
                destination = chosen.join(format!("{base} ({counter})"));
                counter += 1;
            }
            let written = disk::write_tree(&destination, &export.files, false)
                .map_err(|error| error.to_string())?;
            Ok(Some(crate::shared::transfer::ExportReport {
                files: written.len(),
                destination: destination.display().to_string(),
                skipped: export.skipped.len(),
                missing_attachments: export.missing_attachments,
            }))
        })
    }
}

/// Tags and backlinks, from the engine.
impl crate::shared::tags::References for Backend {
    fn document_tags(
        &self,
        workspace: crate::shared::ItemId,
        resource: crate::shared::ItemId,
    ) -> crate::shared::Reply<Vec<String>> {
        let result = self
            .engine()
            .document_tags(Id::from(workspace), Id::from(resource))
            .map_err(|error| describe(&error));
        Box::pin(futures::future::ready(result))
    }

    fn set_document_tags(
        &self,
        workspace: crate::shared::ItemId,
        resource: crate::shared::ItemId,
        tags: Vec<String>,
    ) -> crate::shared::Reply<()> {
        let result = self
            .engine()
            .set_document_tags(Id::from(workspace), Id::from(resource), &tags, now())
            .map_err(|error| describe(&error));
        if result.is_ok() {
            self.changed();
        }
        Box::pin(futures::future::ready(result))
    }

    fn workspace_tags(
        &self,
        workspace: crate::shared::ItemId,
    ) -> crate::shared::Reply<Vec<String>> {
        let result = self
            .engine()
            .workspace_tags(Id::from(workspace))
            .map(|tags| tags.into_iter().map(|(tag, _)| tag).collect())
            .map_err(|error| describe(&error));
        Box::pin(futures::future::ready(result))
    }

    fn backlinks(
        &self,
        workspace: crate::shared::ItemId,
        resource: crate::shared::ItemId,
    ) -> crate::shared::Reply<Vec<crate::shared::DocumentItem>> {
        let result = self
            .engine()
            .backlinks(Id::from(workspace), Id::from(resource))
            .map(|documents| {
                documents
                    .into_iter()
                    .map(|document| crate::shared::DocumentItem {
                        resource: document.resource.into(),
                        title: document.title,
                        kind: document.kind,
                        parent: document.parent.map(Into::into),
                        trashed: document.trashed,
                    })
                    .collect()
            })
            .map_err(|error| describe(&error));
        Box::pin(futures::future::ready(result))
    }
}
