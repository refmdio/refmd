//! The RefMD command-line client (`docs/cli.md`).
//!
//! It is a device of its own, with its own database, keys, and sign-in. It
//! reads and changes workspaces through the client engine, synchronizing with
//! the server around each command.

mod auth;
mod browser;
mod cli;
mod commands;
mod editor;
mod error;
mod mcp;
mod path;
mod plugin;
mod remote;
mod settings;
mod share;
mod skill;
#[cfg(test)]
mod testing;

use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use refmd_engine::Engine;
use refmd_engine::document::KIND_FOLDER;
use refmd_engine::keystore::KeyStorage;
use refmd_engine::platform_keys::PlatformKeyStorage;
use refmd_engine::session::auth::{self as engine_auth, Server};
use refmd_engine::session::{Paths, Profile, SessionOptions, resume, run_blocking};
use refmd_engine::store::Store;
use serde_json::json;

use crate::cli::{
    AccountCommand, AttachmentsCommand, Change, Cli, Command, CommentsCommand, DeviceCommand,
    Global, HistoryCommand, LinksCommand, Read_, TagsCommand, TrashCommand, WorkspaceCommand,
};
use crate::commands::Report;
use crate::error::{CliError, ErrorKind};
use crate::path::{Path, Target};
use crate::remote::{Offline, Online, Remote};

/// The credential store service of the command-line client's database keys.
const KEY_SERVICE: &str = "RefMD command line";

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.global.json;
    match run(cli) {
        Ok(report) => {
            print_report(&report, json);
            ExitCode::SUCCESS
        }
        Err(error) => {
            if json {
                let value =
                    json!({ "error": { "kind": error.kind.name(), "message": error.message } });
                eprintln!("{value}");
            } else {
                eprintln!("refmd: {error}");
            }
            error.kind.exit_code()
        }
    }
}

fn print_report(report: &Report, json: bool) {
    if report.silent {
        return;
    }
    for warning in &report.warnings {
        if json {
            eprintln!("{}", json!({ "warning": warning }));
        } else {
            eprintln!("refmd: {warning}");
        }
    }
    let mut stdout = std::io::stdout().lock();
    let _ = if json {
        writeln!(stdout, "{}", report.json)
    } else if report.raw {
        stdout.write_all(report.text.as_bytes())
    } else if report.text.is_empty() {
        Ok(())
    } else {
        writeln!(stdout, "{}", report.text)
    };
}

/// The settings shared by every command.
pub(crate) struct Context {
    pub(crate) options: SessionOptions,
    pub(crate) guest_root: PathBuf,
    pub(crate) server: Option<String>,
    pub(crate) account: Option<String>,
    pub(crate) timeout: Duration,
}

impl Context {
    fn new(global: &Global) -> Result<Self, CliError> {
        let root = match &global.data_dir {
            Some(directory) => directory.clone(),
            None => dirs::data_local_dir()
                .ok_or_else(|| CliError::failure("no data directory; use --data-dir"))?
                .join("refmd-cli"),
        };
        let guest_root = root.join("guests");
        let paths = Paths::at(root);
        let keys: Arc<dyn KeyStorage + Send + Sync> = Arc::new(PlatformKeyStorage::new(
            KEY_SERVICE,
            Some(paths.key_directory()),
        ));
        Ok(Self {
            options: SessionOptions {
                paths,
                keys,
                client: engine_auth::CLI_CLIENT,
            },
            guest_root,
            server: global.server.clone(),
            account: global.account.clone(),
            timeout: Duration::from_secs(global.timeout),
        })
    }

    /// The server named by `--server`, for signing in.
    fn server_to_sign_in(&self) -> Result<Server, CliError> {
        let text = self
            .server
            .clone()
            .or_else(|| {
                self.options
                    .paths
                    .profiles()
                    .first()
                    .map(|profile| profile.server.clone())
            })
            .ok_or_else(|| CliError::usage("give the server with --server"))?;
        Server::parse(&text).map_err(CliError::usage)
    }

    /// The signed-in account to use: filtered by `--server` and/or `--account`,
    /// or the most recently used.
    fn profile(&self) -> Result<Profile, CliError> {
        let profiles = self.options.paths.profiles();
        let wanted_origin = match &self.server {
            Some(text) => Some(Server::parse(text).map_err(CliError::usage)?.origin()),
            None => None,
        };
        let wanted_account = match &self.account {
            Some(raw) => Some(path::parse_id(raw)?),
            None => None,
        };
        let profile = profiles.into_iter().find(|profile| {
            let server_ok = wanted_origin
                .as_ref()
                .is_none_or(|origin| &profile.server == origin);
            let account_ok = wanted_account.is_none_or(|id| profile.account == id);
            server_ok && account_ok
        });
        profile.ok_or_else(|| CliError::signed_out("not signed in; run `refmd login`"))
    }

    /// Opens the engine of a profile without connecting.
    fn open_offline(&self, profile: &Profile) -> Result<Offline, CliError> {
        let server = Server::parse(&profile.server).map_err(CliError::failure)?;
        let key = self
            .options
            .keys
            .load(&Paths::key_name(&server, &profile.account))
            .map_err(|error| CliError::failure(error.to_string()))?
            .ok_or_else(|| {
                CliError::signed_out("this device's data key is missing; run `refmd login`")
            })?;
        let store = Store::open(
            &self.options.paths.database(&server, &profile.account),
            &key,
        )
        .map_err(|error| CliError::failure(error.to_string()))?;
        Ok(Offline::new(Engine::open(store)?))
    }

    /// Opens the session of a profile, which synchronizes in the background.
    fn open_online(&self, profile: &Profile) -> Result<Online, CliError> {
        Online::new(resume(self.options.clone(), profile)?, self.timeout)
    }

    /// Opens the engine for a command that only reads, attaching any
    /// synchronization warnings to the returned report so `--json` formats them.
    fn read_with(
        &self,
        read: &Read_,
        command: impl FnOnce(&dyn Remote) -> Result<Report, CliError>,
    ) -> Result<Report, CliError> {
        let profile = self.profile()?;
        if read.sync {
            let mut online = self.open_online(&profile)?;
            let mut warnings = online.sync()?;
            let mut report = command(&online)?;
            warnings.extend(report.warnings);
            report.warnings = warnings;
            Ok(report)
        } else {
            let offline = self.open_offline(&profile)?;
            command(&offline)
        }
    }

    /// Opens the engine for a command that changes workspaces: synchronized
    /// first, unless offline, returning any pre-sync warnings.
    fn writer(&self, change: &Change) -> Result<(Box<dyn Remote>, Vec<String>), CliError> {
        let profile = self.profile()?;
        if change.offline {
            return Ok((Box::new(self.open_offline(&profile)?), Vec::new()));
        }
        let mut online = self.open_online(&profile)?;
        let warnings = online.sync()?;
        Ok((Box::new(online), warnings))
    }
}

/// Runs a changing command and sends its change.
fn change(
    context: &Context,
    options: &Change,
    command: impl FnOnce(&dyn Remote) -> Result<Report, CliError>,
) -> Result<Report, CliError> {
    let (mut remote, mut warnings) = context.writer(options)?;
    let mut report = command(&*remote)?;
    warnings.extend(report.warnings);
    warnings.extend(remote.sync()?);
    if options.offline {
        warnings.push("the change is kept on this device until the next synchronization".into());
    }
    report.warnings = warnings;
    Ok(report)
}

fn run(cli: Cli) -> Result<Report, CliError> {
    if let Command::Skill(command) = cli.command {
        return skill::run(command);
    }
    if let Command::Plugin(command) = cli.command {
        return plugin::run(command);
    }
    let context = Context::new(&cli.global)?;
    match cli.command {
        Command::Skill(_) | Command::Plugin(_) => unreachable!(),
        Command::Login {
            browser,
            recovery_key,
            restricted,
        } => auth::login(&context, &browser, recovery_key, restricted),
        Command::Account(command) => run_account_command(&context, command),
        Command::Logout { force } => auth::logout(&context, force),
        Command::Device(command) => run_device_command(&context, command),
        Command::Status => auth::status(&context),
        Command::Sync => run_sync_command(&context),
        Command::Workspace(command) => run_workspace_command(&context, command),
        Command::Ls {
            path,
            long,
            recursive,
            read,
        } => context.read_with(&read, |remote| {
            commands::ls(remote, path.as_deref(), long, recursive)
        }),
        Command::Cat { path, read } => {
            context.read_with(&read, |remote| commands::cat(remote, &path))
        }
        Command::Edit {
            path,
            change: options,
        } => change(&context, &options, |remote| {
            commands::edit(remote, &path, run_editor)
        }),
        Command::Write {
            path,
            file,
            doc_type,
            parents,
            change: options,
        } => run_write_command(
            &context,
            &path,
            file,
            doc_type.as_deref(),
            parents,
            &options,
        ),
        Command::Mkdir {
            path,
            parents,
            change: options,
        } => change(&context, &options, |remote| {
            commands::mkdir(remote, &path, parents)
        }),
        Command::Mv {
            path,
            destination,
            root,
            change: options,
        } => {
            if destination.is_none() && !root {
                return Err(CliError::usage(
                    "give the destination folder, or --root for the top of the workspace",
                ));
            }
            change(&context, &options, |remote| {
                commands::mv(remote, &path, destination.as_deref())
            })
        }
        Command::Rename {
            path,
            title,
            change: options,
        } => change(&context, &options, |remote| {
            commands::rename(remote, &path, &title)
        }),
        Command::Rm {
            path,
            change: options,
        } => change(&context, &options, |remote| commands::rm(remote, &path)),
        Command::Trash(command) => run_trash_command(&context, command),
        Command::Search {
            query,
            workspace,
            read,
        } => context.read_with(&read, |remote| {
            commands::search(remote, &query, workspace.as_deref())
        }),
        Command::Export {
            path,
            directory,
            force,
            backup,
            read,
        } => context.read_with(&read, |remote| {
            commands::export_with_mode(remote, &path, &directory, force, backup)
        }),
        Command::Import {
            source,
            path,
            overwrite,
            change: options,
        } => change(&context, &options, |remote| {
            commands::import(remote, &source, &path, overwrite)
        }),
        Command::Attach {
            document,
            file,
            name,
            change: options,
        } => run_attach_file(&context, &document, &file, name, &options),
        Command::Attachments(command) => run_attachments_command(&context, command),
        Command::Tags(command) => run_tags_command(&context, command),
        Command::Comments(command) => run_comments_command(&context, command),
        Command::History(command) => run_history_command(&context, command),
        Command::Links(command) => run_links_command(&context, command),
        Command::Watch {
            workspace,
            interval,
            once,
        } => watch_workspace(
            &context,
            workspace.as_deref(),
            interval,
            once,
            cli.global.json,
        ),
        Command::Config(command) => settings::run_config(&context, command),
        Command::Theme(command) => settings::run_theme(&context, command),
        Command::Share(args) => share::run(
            args,
            context.guest_root.clone(),
            &*context.options.keys,
            context.timeout,
        ),
        Command::Publish {
            path,
            withdraw,
            allow_search_engines,
        } => publish(&context, &path, withdraw, allow_search_engines),
        Command::Mcp {
            read_only,
            workspaces,
            offline,
            allow_shared,
            full_device,
            name,
            http,
        } => serve_mcp(
            &context,
            &McpOptions {
                read_only,
                workspaces,
                offline,
                allow_shared,
                full_device,
                name,
                http,
            },
        ),
    }
}

fn run_account_command(context: &Context, command: AccountCommand) -> Result<Report, CliError> {
    match command {
        AccountCommand::Create(browser) => auth::create_account(context, &browser),
        AccountCommand::Usage => auth::account_usage(context),
        AccountCommand::Handle { set } => auth::account_handle(context, set.as_deref()),
        AccountCommand::Invites => auth::account_invites(context),
        AccountCommand::AcceptInvite { id } => auth::account_accept_invite(context, &id),
        AccountCommand::DeclineInvite { id } => auth::account_decline_invite(context, &id),
        AccountCommand::SignOutEverywhere { yes } => {
            auth::account_sign_out_everywhere(context, yes)
        }
        AccountCommand::Delete {
            send_code,
            password,
            code,
            yes,
        } => auth::account_delete(
            context,
            send_code,
            password.as_deref(),
            code.as_deref(),
            yes,
        ),
    }
}

fn run_device_command(context: &Context, command: DeviceCommand) -> Result<Report, CliError> {
    match command {
        DeviceCommand::List => auth::device_list(context),
        DeviceCommand::Add {
            emoji,
            restricted,
            workspaces,
            edit,
            delete,
            read_only,
        } => {
            let scope = restricted.then_some(auth::RestrictedScope {
                workspaces,
                edit,
                delete,
                read_only,
            });
            auth::device_add(context, emoji.as_deref(), scope.as_ref())
        }
        DeviceCommand::Revoke {
            device,
            recovery_key,
        } => auth::device_revoke(context, &device, recovery_key.as_deref()),
    }
}

fn run_sync_command(context: &Context) -> Result<Report, CliError> {
    let mut online = context.open_online(&context.profile()?)?;
    run_sync_with(&mut online)
}

fn run_sync_with(remote: &mut dyn Remote) -> Result<Report, CliError> {
    let warnings = remote.sync()?;
    let pending = remote.lock()?.scopes_with_outbox()?.len();
    if pending > 0 {
        return Err(CliError::failure(format!(
            "synchronization incomplete: {pending} scope(s) still have unsent changes"
        )));
    }
    let mut report = Report {
        text: "Synchronized".into(),
        json: json!({ "synchronized": true, "waiting_scopes": pending }),
        ..Report::default()
    };
    report.warnings = warnings;
    Ok(report)
}

fn run_workspace_command(context: &Context, command: WorkspaceCommand) -> Result<Report, CliError> {
    match command {
        WorkspaceCommand::List { read } => context.read_with(&read, commands::workspace_list),
        WorkspaceCommand::Create {
            name,
            change: options,
        } => change(context, &options, |remote| {
            commands::workspace_create(remote, &name)
        }),
        WorkspaceCommand::Delete { workspace, yes } => {
            if !yes {
                return Err(CliError::usage(
                    "pass --yes to confirm permanent workspace deletion",
                ));
            }
            change(context, &Change { offline: false }, |remote| {
                commands::workspace_delete(remote, &workspace)
            })
        }
        WorkspaceCommand::Leave { workspace, yes } => {
            if !yes {
                return Err(CliError::usage(
                    "pass --yes to confirm leaving the workspace",
                ));
            }
            change(context, &Change { offline: false }, |remote| {
                commands::workspace_leave(remote, &workspace)
            })
        }
        WorkspaceCommand::Members { workspace, read } => context.read_with(&read, |remote| {
            commands::workspace_members(remote, &workspace)
        }),
        WorkspaceCommand::PromoteOwner { workspace, account } => {
            change(context, &Change { offline: false }, |remote| {
                commands::workspace_promote_owner(remote, &workspace, &account)
            })
        }
        WorkspaceCommand::TransferOwner {
            workspace,
            account,
            demote_role,
        } => change(context, &Change { offline: false }, |remote| {
            commands::workspace_transfer_owner(remote, &workspace, &account, demote_role.as_deref())
        }),
        WorkspaceCommand::Invite {
            workspace,
            target,
            role,
        } => auth::workspace_invite(context, &workspace, &target, &role),
        WorkspaceCommand::RemoveMember { workspace, account } => {
            change(context, &Change { offline: false }, |remote| {
                commands::workspace_remove_member(remote, &workspace, &account)
            })
        }
        WorkspaceCommand::SetRole {
            workspace,
            account,
            role,
        } => change(context, &Change { offline: false }, |remote| {
            commands::workspace_set_role(remote, &workspace, &account, &role)
        }),
    }
}

fn run_write_command(
    context: &Context,
    path: &str,
    file: Option<PathBuf>,
    doc_type: Option<&str>,
    parents: bool,
    options: &Change,
) -> Result<Report, CliError> {
    let text = match file {
        Some(file) => std::fs::read_to_string(&file)
            .map_err(|error| CliError::failure(format!("{}: {error}", file.display())))?,
        None => {
            if std::io::stdin().is_terminal() {
                eprintln!("refmd: reading the text from standard input; end it with Ctrl-D");
            }
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text)?;
            text
        }
    };
    change(context, options, |remote| {
        commands::write_typed(remote, path, &text, doc_type, parents)
    })
}

fn run_trash_command(context: &Context, command: TrashCommand) -> Result<Report, CliError> {
    match command {
        TrashCommand::List { workspace, read } => context.read_with(&read, |remote| {
            commands::trash_list(remote, workspace.as_deref())
        }),
        TrashCommand::Restore {
            path,
            change: options,
        } => change(context, &options, |remote| {
            commands::trash_restore(remote, &path)
        }),
        TrashCommand::Purge {
            path,
            yes,
            change: options,
        } => {
            if !yes {
                if !std::io::stdin().is_terminal() {
                    return Err(CliError::usage(
                        "purging deletes permanently; confirm with --yes",
                    ));
                }
                eprint!("refmd: delete {path} permanently, for every member? [y/N] ");
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
                    return Err(CliError::failure("nothing was deleted"));
                }
            }
            change(context, &options, |remote| {
                commands::trash_purge(remote, &path)
            })
        }
    }
}

fn run_attach_file(
    context: &Context,
    document: &str,
    file: &std::path::Path,
    name: Option<String>,
    options: &Change,
) -> Result<Report, CliError> {
    let bytes = std::fs::read(file)
        .map_err(|error| CliError::failure(format!("{}: {error}", file.display())))?;
    let filename = name
        .filter(|value| !value.trim().is_empty())
        .or_else(|| file.file_name().and_then(|s| s.to_str()).map(str::to_owned))
        .ok_or_else(|| CliError::usage("give an attachment filename with --name"))?;
    change(context, options, |remote| {
        commands::attach(remote, document, &filename, &bytes)
    })
}

fn run_attachments_command(
    context: &Context,
    command: AttachmentsCommand,
) -> Result<Report, CliError> {
    match command {
        AttachmentsCommand::List { document, read } => context.read_with(&read, |remote| {
            commands::attachments_list(remote, &document)
        }),
        AttachmentsCommand::Get {
            document,
            attachment,
            output,
            read,
        } => context.read_with(&read, |remote| {
            commands::attachments_get(remote, &document, &attachment, &output)
        }),
        AttachmentsCommand::Add {
            document,
            file,
            name,
            change: options,
        } => run_attach_file(context, &document, &file, name, &options),
        AttachmentsCommand::Delete {
            document,
            attachment,
            change: options,
        } => change(context, &options, |remote| {
            commands::attachments_delete(remote, &document, &attachment)
        }),
    }
}

fn run_tags_command(context: &Context, command: TagsCommand) -> Result<Report, CliError> {
    match command {
        TagsCommand::List { workspace, read } => context.read_with(&read, |remote| {
            commands::tags_list(remote, workspace.as_deref())
        }),
        TagsCommand::Get { document, read } => {
            context.read_with(&read, |remote| commands::tags_get(remote, &document))
        }
        TagsCommand::Set {
            document,
            tags,
            change: options,
        } => change(context, &options, |remote| {
            commands::tags_set(remote, &document, &tags)
        }),
    }
}

fn run_comments_command(context: &Context, command: CommentsCommand) -> Result<Report, CliError> {
    match command {
        CommentsCommand::List { document, read } => {
            context.read_with(&read, |remote| commands::comments_list(remote, &document))
        }
        CommentsCommand::Post {
            document,
            text,
            thread,
            change: options,
        } => change(context, &options, |remote| {
            commands::comments_post(remote, &document, &text, thread.as_deref())
        }),
        CommentsCommand::Resolve {
            document,
            thread,
            reopen,
            change: options,
        } => change(context, &options, |remote| {
            commands::comments_resolve(remote, &document, &thread, !reopen)
        }),
    }
}

fn run_history_command(context: &Context, command: HistoryCommand) -> Result<Report, CliError> {
    match command {
        HistoryCommand::List {
            document,
            limit,
            read,
        } => context.read_with(&read, |remote| {
            commands::history_list(remote, &document, limit)
        }),
        HistoryCommand::Show {
            document,
            version,
            read,
        } => context.read_with(&read, |remote| {
            commands::history_show(remote, &document, &version)
        }),
        HistoryCommand::Restore {
            document,
            version,
            change: options,
        } => change(context, &options, |remote| {
            commands::history_restore(remote, &document, &version)
        }),
    }
}

fn run_links_command(context: &Context, command: LinksCommand) -> Result<Report, CliError> {
    match command {
        LinksCommand::List { workspace, read } => {
            let server = context.profile()?.server;
            context.read_with(&read, |remote| {
                commands::links_list(remote, &workspace, &server)
            })
        }
        LinksCommand::Create {
            path,
            level,
            expires_hours,
            guest_limit,
            change: options,
        } => {
            let server = context.profile()?.server;
            change(context, &options, |remote| {
                commands::links_create(remote, &path, &level, expires_hours, guest_limit, &server)
            })
        }
        LinksCommand::Revoke {
            workspace,
            link,
            change: options,
        } => change(context, &options, |remote| {
            commands::links_revoke(remote, &workspace, &link)
        }),
    }
}

/// `mcp`: serves the account's documents over standard input and output
/// until standard input ends.
fn serve_mcp(context: &Context, options: &McpOptions) -> Result<Report, CliError> {
    let profile = context.profile()?;
    {
        let offline = context.open_offline(&profile)?;
        let engine = offline.lock()?;
        let restricted = engine.is_restricted_device()?;
        mcp_device_allowed(restricted, engine.is_full_device()?, options.full_device)?;
    }
    let mut remote: Box<dyn Remote> = if options.offline {
        Box::new(context.open_offline(&profile)?)
    } else {
        let mut online = context.open_online(&profile)?;
        // Serve what this device holds even if the server is unreachable;
        // the session keeps synchronizing in the background.
        match online.sync() {
            Ok(warnings) => {
                for warning in warnings {
                    eprintln!("refmd: {warning}");
                }
            }
            Err(error) if error.kind == ErrorKind::Offline => eprintln!("refmd: {error}"),
            Err(error) => return Err(error),
        }
        Box::new(online)
    };
    let visible = if options.workspaces.is_empty() {
        None
    } else {
        let engine = remote.lock()?;
        Some(
            resolve_workspace_flags(&engine, &options.workspaces)?
                .into_iter()
                .collect(),
        )
    };
    let access = mcp::access::Access::for_device(&*remote.lock()?, visible, options.read_only)
        .allowing_shared(options.allow_shared);
    let (device, _) = commands::device_access(&*remote.lock()?);
    if !access.is_restricted() {
        eprintln!("refmd: serving every workspace of the account from a device with full access");
    }
    let scope_summary = if options.read_only {
        format!("{device} (read-only)")
    } else {
        device.to_owned()
    };
    let mut server = mcp::Server::new_with_name(&mut *remote, access, options.name.clone());
    if let Some(http_config) = options.http.clone().into_config(scope_summary) {
        mcp::http::serve_account(&mut server, &http_config)?;
    } else {
        eprintln!(
            "refmd: serving the Model Context Protocol on standard input and output as a {device}"
        );
        let stdin = std::io::stdin().lock();
        let stdout = std::io::stdout().lock();
        server.serve(stdin, stdout)?;
    }
    Ok(Report {
        silent: true,
        ..Report::default()
    })
}

/// The options of `refmd mcp`.
struct McpOptions {
    read_only: bool,
    workspaces: Vec<String>,
    offline: bool,
    allow_shared: bool,
    full_device: bool,
    name: Option<String>,
    http: mcp::http::HttpTransportArgs,
}

/// Whether `refmd mcp` may run on this device: a device with limited access
/// always, and a device with full access only when asked to, since an AI
/// tool could then reach every workspace of the account.
fn mcp_device_allowed(restricted: bool, full: bool, full_device: bool) -> Result<(), CliError> {
    if restricted || (full && full_device) {
        return Ok(());
    }
    if full {
        return Err(CliError::usage(
            "this device has full access to the account; give AI tools a device with limited access \
             (`refmd login --restricted` with its own --data-dir), or pass --full-device to serve \
             every workspace from this one",
        ));
    }
    Err(CliError::signed_out(
        "this device has not been added to the account yet; run `refmd login --restricted`",
    ))
}

/// `publish`: uploads the document's Markdown text to the server, which
/// serves it as a public page, with a request this device signs (sync,
/// section 8.4).
fn publish(
    context: &Context,
    target: &str,
    withdraw: bool,
    allow_search_engines: bool,
) -> Result<Report, CliError> {
    let mut online = context.open_online(&context.profile()?)?;
    let warnings = online.sync()?;
    let (workspace, item) = {
        let engine = online.lock()?;
        match path::resolve(&engine, &Path::parse(target)?)? {
            Target::Item { workspace, item } if item.kind != KIND_FOLDER => (workspace, item),
            _ => return Err(CliError::usage(format!("{target} is not a document"))),
        }
    };
    let api = online.session().api();
    let report = if withdraw {
        run_blocking(api.withdraw(workspace, item.resource))?.map_err(publication_error)?;
        Report::new(
            format!("Withdrew the publication of {target}"),
            json!({ "withdrawn": true }),
        )
    } else {
        // Diagrams stay as code: the command line runs no renderer plugins.
        let draft = api
            .publication_draft(workspace, item.resource)
            .map_err(publication_error)?;
        let options = refmd_engine::session::api::PublishOptions {
            listed: allow_search_engines,
            language: None,
            theme: None,
        };
        let url = run_blocking(api.publish_text(workspace, item.resource, &draft, &options))?
            .map_err(publication_error)?;
        Report::new(
            format!("Published {target} as plaintext at {url}"),
            json!({ "url": url }),
        )
    };
    Ok(Report { warnings, ..report })
}

pub(crate) fn resolve_workspace_flags(
    engine: &refmd_engine::Engine,
    workspaces: &[String],
) -> Result<Vec<refmd_protocol::wire::Id>, CliError> {
    workspaces
        .iter()
        .map(|name| {
            let parsed = Path::parse(name)?;
            if !parsed.items.is_empty() {
                return Err(CliError::usage(format!(
                    "--workspace {name} names more than a workspace"
                )));
            }
            path::resolve_workspace(engine, &parsed.workspace)
        })
        .collect()
}

/// The command-line error of a refused or failed publication.
fn publication_error(error: refmd_engine::session::SessionError) -> CliError {
    match error {
        refmd_engine::session::SessionError::Engine(refmd_engine::Error::Refused(_)) => {
            CliError::failure("you are not allowed to publish in this workspace")
        }
        other => other.into(),
    }
}

/// `watch`: synchronizes continuously and prints document additions, updates,
/// and removals until interrupted (or once with `--once`).
fn watch_workspace(
    context: &Context,
    workspace_filter: Option<&str>,
    interval_secs: u64,
    once: bool,
    as_json: bool,
) -> Result<Report, CliError> {
    let profile = context.profile()?;
    let mut online = context.open_online(&profile)?;
    let _ = online.sync()?;
    let only_workspace = if let Some(filter) = workspace_filter {
        let engine = online.lock()?;
        Some(path::resolve_workspace(
            &engine,
            &Path::parse(filter)?.workspace,
        )?)
    } else {
        None
    };

    type WatchSnapshot = std::collections::BTreeMap<
        (refmd_engine::Id, refmd_engine::Id),
        (String, String, [u8; 32]),
    >;

    let snapshot = |online: &Online| -> Result<WatchSnapshot, CliError> {
        use sha2::Digest as _;
        let engine = online.lock()?;
        let mut map = std::collections::BTreeMap::new();
        for ws in engine.workspaces()? {
            if only_workspace.is_some_and(|w| w != ws.workspace) {
                continue;
            }
            let ws_name = ws
                .name
                .unwrap_or_else(|| format!("@{}", engine_auth::encode_id(&ws.workspace)));
            let docs = engine.documents(ws.workspace)?;
            for doc in &docs {
                let hash: [u8; 32] = if doc.kind == KIND_FOLDER {
                    [0u8; 32]
                } else {
                    let text = engine
                        .document_text(ws.workspace, doc.resource)
                        .unwrap_or_default();
                    sha2::Sha256::digest(text.as_bytes()).into()
                };
                let full_path = path::item_path(&ws_name, &docs, doc);
                map.insert(
                    (ws.workspace, doc.resource),
                    (full_path, doc.title.clone(), hash),
                );
            }
        }
        Ok(map)
    };

    let mut prev = snapshot(&online)?;
    if once {
        let count = prev.len();
        return Ok(Report::new(
            format!("Synchronized {count} item(s)"),
            json!({ "event": "snapshot", "count": count }),
        ));
    }

    let interval = Duration::from_secs(interval_secs.max(1));
    loop {
        std::thread::sleep(interval);
        if let Err(err) = online.sync() {
            if err.kind == ErrorKind::SignedOut {
                return Err(err);
            }
            eprintln!("refmd: sync warning: {err}");
            continue;
        }
        let next = snapshot(&online)?;
        let mut stdout = std::io::stdout().lock();
        for ((ws, res), (p, title, len)) in &next {
            match prev.get(&(*ws, *res)) {
                None => {
                    if as_json {
                        let _ = writeln!(
                            stdout,
                            "{}",
                            json!({
                                "event": "added",
                                "workspace": engine_auth::encode_id(ws),
                                "id": engine_auth::encode_id(res),
                                "path": p,
                                "title": title,
                            })
                        );
                    } else {
                        let _ = writeln!(stdout, "+ {p}");
                    }
                }
                Some((old_p, old_title, old_len))
                    if old_p != p || old_title != title || old_len != len =>
                {
                    if as_json {
                        let _ = writeln!(
                            stdout,
                            "{}",
                            json!({
                                "event": "updated",
                                "workspace": engine_auth::encode_id(ws),
                                "id": engine_auth::encode_id(res),
                                "path": p,
                                "title": title,
                            })
                        );
                    } else {
                        let _ = writeln!(stdout, "~ {p}");
                    }
                }
                _ => {}
            }
        }
        for ((ws, res), (p, title, _)) in &prev {
            if !next.contains_key(&(*ws, *res)) {
                if as_json {
                    let _ = writeln!(
                        stdout,
                        "{}",
                        json!({
                            "event": "removed",
                            "workspace": engine_auth::encode_id(ws),
                            "id": engine_auth::encode_id(res),
                            "path": p,
                            "title": title,
                        })
                    );
                } else {
                    let _ = writeln!(stdout, "- {p}");
                }
            }
        }
        let _ = stdout.flush();
        prev = next;
    }
}

/// Opens the text in the user's editor and returns the edited text.
fn run_editor(text: &str) -> Result<String, CliError> {
    editor::edit(&editor::command(), &editor::base_directory()?, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_mcp_from_full_devices_only_when_asked() {
        assert!(mcp_device_allowed(true, false, false).is_ok());
        let refused = mcp_device_allowed(false, true, false).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Usage);
        assert!(refused.message.contains("--full-device"));
        assert!(mcp_device_allowed(false, true, true).is_ok());
        assert_eq!(
            mcp_device_allowed(false, false, true).unwrap_err().kind,
            ErrorKind::SignedOut
        );
    }

    #[test]
    fn run_sync_with_fails_when_outbox_scopes_remain_pending() {
        let mut engine = refmd_engine::Engine::open(
            refmd_engine::store::Store::open_in_memory(
                &refmd_engine::store::DatabaseKey::generate().unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        engine.create_account(1).unwrap();
        engine.create_workspace("Notes", 2).unwrap();
        assert!(
            !engine.scopes_with_outbox().unwrap().is_empty(),
            "creating a workspace should enqueue outbox work"
        );
        let mut remote = remote::Offline::new(engine);
        let err = run_sync_with(&mut remote)
            .expect_err("sync must fail when outbox scopes remain pending");
        assert_eq!(err.kind, ErrorKind::Failure);
    }
}
