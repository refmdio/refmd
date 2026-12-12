//! The RefMD command-line client (`docs/cli.md`).
//!
//! It is a device of its own, with its own database, keys, and sign-in. It
//! reads and changes workspaces through the client engine, synchronizing with
//! the server around each command.

mod browser;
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

use clap::{Args, Parser, Subcommand};
use refmd_engine::Engine;
use refmd_engine::document::KIND_FOLDER;
use refmd_engine::keystore::KeyStorage;
use refmd_engine::platform_keys::PlatformKeyStorage;
use refmd_engine::session::auth::{self, Server, encode_id};
use refmd_engine::session::{Paths, Profile, SessionOptions, SignIn, resume, run_blocking};
use refmd_engine::store::Store;
use refmd_protocol::account::ScopeEntry;
use refmd_protocol::authorization::{Permission, Permissions};
use serde_json::{Value, json};

use crate::commands::{Report, now};
use crate::error::{CliError, ErrorKind};
use crate::path::{Path, Target};
use crate::remote::{Offline, Online, Remote};

/// The credential store service of the command-line client's database keys.
const KEY_SERVICE: &str = "RefMD command line";

#[derive(Parser)]
#[command(
    name = "refmd",
    version,
    about = "The RefMD command-line client",
    after_help = "AI agents: run `refmd skill install` (or `refmd skill print`) to install or read the RefMD agent skill."
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Global {
    /// The server, such as `https://refmd.example`. Defaults to the most
    /// recently used one.
    #[arg(long, global = true, env = "REFMD_SERVER")]
    server: Option<String>,

    /// The directory of this client's databases and settings.
    #[arg(long, global = true, env = "REFMD_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Prints results and errors as JSON.
    #[arg(long, global = true)]
    json: bool,

    /// How long to wait for the server, in seconds.
    #[arg(long, global = true, default_value_t = 60)]
    timeout: u64,
}

#[derive(Subcommand)]
enum Command {
    /// Signs in to the server through the browser, adding this device to the
    /// account if it is not one of its devices yet.
    Login {
        #[command(flatten)]
        browser: Browser,
        /// Adds this device with the account's recovery key, read from
        /// standard input, instead of approving it on another device.
        #[arg(long, conflicts_with = "restricted")]
        recovery_key: bool,
        /// Asks to be added with limited access to some workspaces, as for an
        /// automation client or an AI tool's MCP server. The other device
        /// chooses the workspaces when it approves.
        #[arg(long)]
        restricted: bool,
    },
    /// Signs out and deletes this device's data.
    Logout {
        /// Deletes changes that have not been sent yet.
        #[arg(long)]
        force: bool,
    },
    /// Shows the accounts on this device and what waits to be sent.
    Status,
    /// Manages the account.
    #[command(subcommand)]
    Account(AccountCommand),
    /// Lists or adds the account's devices.
    #[command(subcommand)]
    Device(DeviceCommand),
    /// Sends local changes and receives the server's.
    Sync,
    /// Lists or creates workspaces.
    #[command(subcommand)]
    Workspace(WorkspaceCommand),
    /// Lists workspaces, or the contents of a workspace or folder.
    Ls {
        path: Option<String>,
        /// Shows kinds and identifiers.
        #[arg(short, long)]
        long: bool,
        /// Lists folders' contents too.
        #[arg(short = 'R', long)]
        recursive: bool,
        #[command(flatten)]
        read: Read_,
    },
    /// Prints a document's text.
    Cat {
        path: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Edits a document in $VISUAL or $EDITOR.
    Edit {
        path: String,
        #[command(flatten)]
        change: Change,
    },
    /// Replaces a document's text with standard input or a file, creating the
    /// document if it does not exist.
    Write {
        path: String,
        /// Reads the text from this file instead of standard input.
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Document type when creating a new document (defaults to `markdown`,
        /// e.g. `org.refmd.bases/base` or `org.refmd.canvas/canvas`).
        #[arg(short = 't', long = "type")]
        doc_type: Option<String>,
        /// Creates missing folders.
        #[arg(short, long)]
        parents: bool,
        #[command(flatten)]
        change: Change,
    },
    /// Creates a folder.
    Mkdir {
        path: String,
        /// Creates missing folders and accepts an existing one.
        #[arg(short, long)]
        parents: bool,
        #[command(flatten)]
        change: Change,
    },
    /// Moves a document or folder into a folder, or to the top of its
    /// workspace.
    Mv {
        path: String,
        /// The folder, or the workspace for its top level.
        destination: Option<String>,
        /// Moves to the top of the workspace.
        #[arg(long, conflicts_with = "destination")]
        root: bool,
        #[command(flatten)]
        change: Change,
    },
    /// Renames a document or folder.
    Rename {
        path: String,
        title: String,
        #[command(flatten)]
        change: Change,
    },
    /// Moves a document or folder, with everything in it, to the trash.
    Rm {
        path: String,
        #[command(flatten)]
        change: Change,
    },
    /// Lists, restores, or permanently deletes what is in the trash.
    #[command(subcommand)]
    Trash(TrashCommand),
    /// Searches titles, text, and tags on this device; #TAG finds a tag.
    Search {
        query: String,
        /// Searches only this workspace.
        #[arg(short, long)]
        workspace: Option<String>,
        #[command(flatten)]
        read: Read_,
    },
    /// Writes documents as Markdown files into a directory.
    Export {
        path: String,
        directory: PathBuf,
        /// Overwrites existing files.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        read: Read_,
    },
    /// Imports Markdown files and directories into a workspace or folder.
    Import {
        source: PathBuf,
        path: String,
        /// Replaces documents with the same title.
        #[arg(long)]
        overwrite: bool,
        #[command(flatten)]
        change: Change,
    },
    /// Serves the account's documents to AI tools as a Model Context
    /// Protocol server over standard input and output.
    Mcp {
        /// Offers only the tools that read.
        #[arg(long)]
        read_only: bool,
        /// Makes only this workspace visible, by name or `@id`; may be
        /// repeated.
        #[arg(long = "workspace", value_name = "WORKSPACE")]
        workspaces: Vec<String>,
        /// Uses the copy on this device without connecting; changes are sent
        /// by the next command that synchronizes.
        #[arg(long)]
        offline: bool,
        /// Allows changes to documents and folders that share links expose,
        /// such as creating a document in a shared folder.
        #[arg(long)]
        allow_shared: bool,
        /// Runs on a device with full access to the account. Without it,
        /// the server runs only on a device with limited access.
        #[arg(long)]
        full_device: bool,
        /// Display name shown on live presence cursors while this MCP server
        /// reads or edits documents (defaults to the MCP client name or "AI Agent").
        #[arg(long, env = "REFMD_MCP_NAME")]
        name: Option<String>,
    },
    /// Publishes a document as a public web page, as plaintext.
    Publish {
        path: String,
        /// Withdraws the publication instead.
        #[arg(long)]
        withdraw: bool,
        /// Allows search engines to list the page; otherwise it asks them
        /// not to.
        #[arg(long, conflicts_with = "withdraw")]
        allow_search_engines: bool,
    },
    /// Attaches a local file to a document (encrypted end-to-end) and prints
    /// its relative path (`attachments/...`) for Markdown links or images.
    Attach {
        /// Target document path or `@id`.
        document: String,
        /// Path to the local file to attach.
        file: PathBuf,
        /// Optional attachment filename (defaults to the file's basename).
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        change: Change,
    },
    /// Works with documents through an E2EE share link as a guest.
    Share(share::ShareArgs),
    /// Reads and updates synchronized UI configuration across devices.
    #[command(subcommand)]
    Config(settings::ConfigCommand),
    /// Installs and switches custom `.refmd-theme` packages across devices.
    #[command(subcommand)]
    Theme(settings::ThemeCommand),
    /// Installs or prints the built-in AI agent skill (`SKILL.md`).
    #[command(subcommand)]
    Skill(skill::SkillCommand),
    /// Scaffolds, packs, and inspects RefMD WebAssembly plugins (Rust, Go, TypeScript).
    #[command(subcommand)]
    Plugin(plugin::PluginCommand),
}

#[derive(Args)]
struct Browser {
    /// Prints the sign-in address without opening a browser.
    #[arg(long)]
    no_browser: bool,
}

/// Options of commands that only read.
#[derive(Args)]
struct Read_ {
    /// Synchronizes with the server first.
    #[arg(long)]
    sync: bool,
}

/// Options of commands that change workspaces.
#[derive(Args)]
struct Change {
    /// Keeps the change on this device; it is sent by the next command that
    /// synchronizes.
    #[arg(long)]
    offline: bool,
}

#[derive(Subcommand)]
enum AccountCommand {
    /// Signs in and creates the account, with this client as its first
    /// device.
    Create(Browser),
    /// Shows storage usage and quota limits for this account and its workspaces.
    Usage,
    /// Signs out every device and revokes all active tokens.
    SignOutEverywhere {
        /// Confirms signing out everywhere without prompting.
        #[arg(long)]
        yes: bool,
    },
    /// Permanently deletes this account and its personal workspaces.
    Delete {
        /// Sends a one-time email verification code for account deletion and exits.
        #[arg(long)]
        send_code: bool,
        /// Current account password for re-authentication.
        #[arg(long)]
        password: Option<String>,
        /// 8-digit emailed verification code for re-authentication.
        #[arg(long)]
        code: Option<String>,
        /// Confirms permanent account deletion.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum TrashCommand {
    /// Lists what is in the trash, in every workspace or in one.
    List {
        workspace: Option<String>,
        #[command(flatten)]
        read: Read_,
    },
    /// Restores a document or folder from the trash.
    Restore {
        path: String,
        #[command(flatten)]
        change: Change,
    },
    /// Deletes a document or folder in the trash permanently, for every
    /// member.
    Purge {
        path: String,
        /// Confirms the permanent deletion without asking.
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        change: Change,
    },
}

#[derive(Subcommand)]
enum DeviceCommand {
    /// Lists the account's devices.
    List,
    /// Approves a new device that asked to join the account: both devices
    /// show the same seven emoji, and the device is added once they match.
    Add {
        /// Approves without asking when the new device shows these emoji,
        /// by name and in order, such as "dog cat lion …"; for scripts that
        /// read them from the new device.
        #[arg(long)]
        emoji: Option<String>,
        /// Adds the device with access only to the workspaces given with
        /// --workspace, as for an automation client or an AI tool's MCP
        /// server.
        #[arg(long, requires = "workspaces")]
        restricted: bool,
        /// A workspace the restricted device may use, by name or `@id`; may
        /// be repeated.
        #[arg(long = "workspace", value_name = "WORKSPACE", requires = "restricted")]
        workspaces: Vec<String>,
        /// Lets the restricted device change documents, not only read and
        /// comment.
        #[arg(long, requires = "restricted")]
        edit: bool,
    },
    /// Revokes another device of this account (revoking a full device requires
    /// --recovery-key).
    Revoke {
        /// Device identifier (base64url, with or without leading `@`).
        device: String,
        /// Account recovery key (required when revoking a full device).
        #[arg(long)]
        recovery_key: Option<String>,
    },
}

#[derive(Subcommand)]
enum WorkspaceCommand {
    /// Lists the workspaces.
    List {
        #[command(flatten)]
        read: Read_,
    },
    /// Creates a workspace.
    Create {
        name: String,
        #[command(flatten)]
        change: Change,
    },
    /// Permanently deletes a workspace (owner on a full device only).
    Delete {
        workspace: String,
        /// Confirms permanent deletion of the workspace.
        #[arg(long)]
        yes: bool,
    },
    /// Leaves a workspace (cannot be used by the sole owner).
    Leave {
        workspace: String,
        /// Confirms leaving the workspace.
        #[arg(long)]
        yes: bool,
    },
    /// Lists the members of a workspace.
    Members {
        workspace: String,
        #[command(flatten)]
        read: Read_,
    },
    /// Promotes another workspace member to co-owner.
    PromoteOwner { workspace: String, account: String },
    /// Atomically transfers ownership to another member and demotes yourself.
    TransferOwner {
        workspace: String,
        account: String,
        /// Role to assign to yourself (defaults to Admin).
        #[arg(long)]
        demote_role: Option<String>,
    },
}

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
struct Context {
    options: SessionOptions,
    guest_root: PathBuf,
    server: Option<String>,
    timeout: Duration,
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
                client: auth::CLI_CLIENT,
            },
            guest_root,
            server: global.server.clone(),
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

    /// The signed-in account to use: the one on `--server`, or the most
    /// recently used.
    fn profile(&self) -> Result<Profile, CliError> {
        let profiles = self.options.paths.profiles();
        let profile = match &self.server {
            Some(text) => {
                let origin = Server::parse(text).map_err(CliError::usage)?.origin();
                profiles
                    .into_iter()
                    .find(|profile| profile.server == origin)
            }
            None => profiles.into_iter().next(),
        };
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

    /// Opens the engine for a command that only reads.
    fn reader(&self, read: &Read_) -> Result<Box<dyn Remote>, CliError> {
        let profile = self.profile()?;
        if read.sync {
            let mut online = self.open_online(&profile)?;
            let warnings = online.sync()?;
            print_warnings(&warnings);
            Ok(Box::new(online))
        } else {
            Ok(Box::new(self.open_offline(&profile)?))
        }
    }

    /// Opens the engine for a command that changes workspaces: synchronized
    /// first, unless offline.
    fn writer(&self, change: &Change) -> Result<Box<dyn Remote>, CliError> {
        let profile = self.profile()?;
        if change.offline {
            return Ok(Box::new(self.open_offline(&profile)?));
        }
        let mut online = self.open_online(&profile)?;
        print_warnings(&online.sync()?);
        Ok(Box::new(online))
    }
}

fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("refmd: {warning}");
    }
}

/// Runs a changing command and sends its change.
fn change(
    context: &Context,
    options: &Change,
    command: impl FnOnce(&dyn Remote) -> Result<Report, CliError>,
) -> Result<Report, CliError> {
    let mut remote = context.writer(options)?;
    let mut report = command(&*remote)?;
    report.warnings.extend(remote.sync()?);
    if options.offline {
        report
            .warnings
            .push("the change is kept on this device until the next synchronization".into());
    }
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
        } => login(&context, &browser, recovery_key, restricted),
        Command::Account(AccountCommand::Create(browser)) => create_account(&context, &browser),
        Command::Account(AccountCommand::Usage) => account_usage(&context),
        Command::Account(AccountCommand::SignOutEverywhere { yes }) => {
            account_sign_out_everywhere(&context, yes)
        }
        Command::Account(AccountCommand::Delete {
            send_code,
            password,
            code,
            yes,
        }) => account_delete(
            &context,
            send_code,
            password.as_deref(),
            code.as_deref(),
            yes,
        ),
        Command::Logout { force } => logout(&context, force),
        Command::Device(DeviceCommand::List) => device_list(&context),
        Command::Device(DeviceCommand::Add {
            emoji,
            restricted,
            workspaces,
            edit,
        }) => {
            let scope = restricted.then_some(RestrictedScope { workspaces, edit });
            device_add(&context, emoji.as_deref(), scope.as_ref())
        }
        Command::Device(DeviceCommand::Revoke {
            device,
            recovery_key,
        }) => device_revoke(&context, &device, recovery_key.as_deref()),
        Command::Status => status(&context),
        Command::Sync => {
            let mut online = context.open_online(&context.profile()?)?;
            let warnings = online.sync()?;
            let pending = online.lock()?.scopes_with_outbox()?.len();
            let mut report = Report {
                text: "Synchronized".into(),
                json: json!({ "synchronized": true, "waiting_scopes": pending }),
                ..Report::default()
            };
            report.warnings = warnings;
            Ok(report)
        }
        Command::Workspace(WorkspaceCommand::List { read }) => {
            commands::workspace_list(&*context.reader(&read)?)
        }
        Command::Workspace(WorkspaceCommand::Create {
            name,
            change: options,
        }) => change(&context, &options, |remote| {
            commands::workspace_create(remote, &name)
        }),
        Command::Workspace(WorkspaceCommand::Delete { workspace, yes }) => {
            if !yes {
                return Err(CliError::usage(
                    "pass --yes to confirm permanent workspace deletion",
                ));
            }
            change(&context, &Change { offline: false }, |remote| {
                commands::workspace_delete(remote, &workspace)
            })
        }
        Command::Workspace(WorkspaceCommand::Leave { workspace, yes }) => {
            if !yes {
                return Err(CliError::usage(
                    "pass --yes to confirm leaving the workspace",
                ));
            }
            change(&context, &Change { offline: false }, |remote| {
                commands::workspace_leave(remote, &workspace)
            })
        }
        Command::Workspace(WorkspaceCommand::Members { workspace, read }) => {
            commands::workspace_members(&*context.reader(&read)?, &workspace)
        }
        Command::Workspace(WorkspaceCommand::PromoteOwner { workspace, account }) => {
            change(&context, &Change { offline: false }, |remote| {
                commands::workspace_promote_owner(remote, &workspace, &account)
            })
        }
        Command::Workspace(WorkspaceCommand::TransferOwner {
            workspace,
            account,
            demote_role,
        }) => change(&context, &Change { offline: false }, |remote| {
            commands::workspace_transfer_owner(remote, &workspace, &account, demote_role.as_deref())
        }),
        Command::Ls {
            path,
            long,
            recursive,
            read,
        } => commands::ls(&*context.reader(&read)?, path.as_deref(), long, recursive),
        Command::Cat { path, read } => commands::cat(&*context.reader(&read)?, &path),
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
        } => {
            let text = match file {
                Some(file) => std::fs::read_to_string(&file)
                    .map_err(|error| CliError::failure(format!("{}: {error}", file.display())))?,
                None => {
                    if std::io::stdin().is_terminal() {
                        eprintln!(
                            "refmd: reading the text from standard input; end it with Ctrl-D"
                        );
                    }
                    let mut text = String::new();
                    std::io::stdin().read_to_string(&mut text)?;
                    text
                }
            };
            change(&context, &options, |remote| {
                commands::write_typed(remote, &path, &text, doc_type.as_deref(), parents)
            })
        }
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
        Command::Trash(TrashCommand::List { workspace, read }) => {
            commands::trash_list(&*context.reader(&read)?, workspace.as_deref())
        }
        Command::Trash(TrashCommand::Restore {
            path,
            change: options,
        }) => change(&context, &options, |remote| {
            commands::trash_restore(remote, &path)
        }),
        Command::Trash(TrashCommand::Purge {
            path,
            yes,
            change: options,
        }) => {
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
            change(&context, &options, |remote| {
                commands::trash_purge(remote, &path)
            })
        }
        Command::Search {
            query,
            workspace,
            read,
        } => commands::search(&*context.reader(&read)?, &query, workspace.as_deref()),
        Command::Export {
            path,
            directory,
            force,
            read,
        } => commands::export(&*context.reader(&read)?, &path, &directory, force),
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
        } => {
            let bytes = std::fs::read(&file)
                .map_err(|error| CliError::failure(format!("{}: {error}", file.display())))?;
            let filename = name
                .filter(|value| !value.trim().is_empty())
                .or_else(|| file.file_name().and_then(|s| s.to_str()).map(str::to_owned))
                .ok_or_else(|| CliError::usage("give an attachment filename with --name"))?;
            change(&context, &options, |remote| {
                commands::attach(remote, &document, &filename, &bytes)
            })
        }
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
        } => serve_mcp(
            &context,
            &McpOptions {
                read_only,
                workspaces,
                offline,
                allow_shared,
                full_device,
                name,
            },
        ),
    }
}

/// Opens `url` in the system browser, or tells the user to.
fn open_browser(url: &str, browser: &Browser) {
    eprintln!("refmd: [1/2] allow account connection in your browser:\n\n  {url}\n");
    if browser.no_browser {
        return;
    }
    let opened = browser::open(url);
    if !opened {
        eprintln!("refmd: could not open a browser; open the address above yourself");
    }
}

fn sign_in(
    context: &Context,
    browser: &Browser,
) -> Result<refmd_engine::session::SignedIn, CliError> {
    let server = context.server_to_sign_in()?;
    let sign_in = SignIn::begin(context.options.clone(), server)?;
    open_browser(sign_in.url(), browser);
    Ok(run_blocking(sign_in.finish())??)
}

/// How long the user has to approve this device on another device.
const ENROLLMENT_TIMEOUT: Duration = Duration::from_secs(600);

/// `login`.
fn login(
    context: &Context,
    browser: &Browser,
    recovery_key: bool,
    restricted: bool,
) -> Result<Report, CliError> {
    // Read the recovery key before the browser opens, so that a script can
    // pipe it.
    let recovery_key = if recovery_key {
        if std::io::stdin().is_terminal() {
            eprint!("Recovery key: ");
        }
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        let key = line.trim().to_owned();
        if key.is_empty() {
            return Err(CliError::usage("give the recovery key on standard input"));
        }
        Some(key)
    } else {
        None
    };
    let signed_in = sign_in(context, browser)?;
    let server = signed_in.server().origin();
    let Some(account) = signed_in.account() else {
        return Err(CliError::signed_out(format!(
            "this user has no account yet; run `refmd account create --server {server}`"
        )));
    };
    let mut online = Online::new(signed_in.add_this_device()?, context.timeout)?;
    let mut warnings = Vec::new();
    let enrolled = |online: &Online| {
        online.session().is_full_device() || online.session().is_restricted_device()
    };
    if !enrolled(&online) {
        match &recovery_key {
            Some(key) => {
                // The recovery backup arrives on the account channel first.
                warnings.extend(online.sync()?);
                online.session().restore_with_recovery_key(key)?;
            }
            None => {
                if restricted {
                    eprintln!(
                        "refmd: [2/2] waiting for encryption-key approval — open your existing RefMD \
                         desktop app or signed-in browser tab and approve this device with limited \
                         access and its workspaces (or run `refmd device add --restricted --workspace NAME` there)"
                    );
                } else {
                    eprintln!(
                        "refmd: [2/2] waiting for encryption-key approval — open your existing RefMD \
                         desktop app or signed-in browser tab and approve this device"
                    );
                }
                online.wait_for_enrollment(ENROLLMENT_TIMEOUT.max(context.timeout), |step| {
                    match step {
                        refmd_engine::Enrolling::Compare { emoji } => eprintln!(
                            "refmd: check that the other device shows these emoji, in this order, \
                             then approve there:\n\n  {}\n",
                            emoji_names(emoji)
                        ),
                        refmd_engine::Enrolling::Declined => {
                            eprintln!("refmd: another device of the account denied this request")
                        }
                        refmd_engine::Enrolling::Expired => eprintln!(
                            "refmd: the request expired; run `refmd login` again to ask again"
                        ),
                        _ => {}
                    }
                })?;
            }
        }
    }
    warnings.extend(online.sync()?);
    let (access, device) = commands::device_access(&*online.lock()?);
    if restricted && device["kind"] == "full" {
        warnings.push(
            "this device was added with full access to the account, not limited access".into(),
        );
    }
    let mut report = Report {
        text: format!(
            "Signed in to {server} as @{} ({access})",
            encode_id(&account)
        ),
        json: json!({ "server": server, "account": encode_id(&account), "device": device }),
        ..Report::default()
    };
    report.warnings = warnings;
    Ok(report)
}

/// The scope of a restricted device to add.
struct RestrictedScope {
    workspaces: Vec<String>,
    edit: bool,
}

/// The names of seven emoji, as a terminal shows them: "dog cat lion …".
fn emoji_names(emoji: &[u8; 7]) -> String {
    emoji
        .iter()
        .map(|index| {
            refmd_protocol::account::ENROLLMENT_EMOJI[usize::from(*index % 64)]
                .0
                .replace('_', "-")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `device list`.
fn device_list(context: &Context) -> Result<Report, CliError> {
    let offline = context.open_offline(&context.profile()?)?;
    let devices = offline.lock()?.devices()?;
    let lines: Vec<String> = devices
        .iter()
        .map(|device| {
            let mut notes = Vec::new();
            if device.this_device {
                notes.push("this device");
            }
            if device.revoked {
                notes.push("revoked");
            } else if !device.full {
                notes.push("restricted");
            }
            let notes = if notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", notes.join(", "))
            };
            format!("@{}{notes}", encode_id(&device.device))
        })
        .collect();
    let json = Value::Array(
        devices
            .iter()
            .map(|device| {
                json!({
                    "id": encode_id(&device.device),
                    "full": device.full,
                    "revoked": device.revoked,
                    "this_device": device.this_device,
                })
            })
            .collect(),
    );
    Ok(Report {
        text: lines.join("\n"),
        json,
        ..Report::default()
    })
}

/// `device add`.
fn device_add(
    context: &Context,
    expected: Option<&str>,
    restricted: Option<&RestrictedScope>,
) -> Result<Report, CliError> {
    let mut online = context.open_online(&context.profile()?)?;
    let mut warnings = online.sync()?;
    // Resolve the scope before the new device waits for it.
    let scope = match restricted {
        None => None,
        Some(restricted) => {
            let engine = online.lock()?;
            let mut permissions = vec![Permission::Comment];
            if restricted.edit {
                permissions.push(Permission::Edit);
            }
            let scope: Vec<ScopeEntry> = resolve_workspace_flags(&engine, &restricted.workspaces)?
                .into_iter()
                .map(|workspace| ScopeEntry {
                    workspace,
                    resource: None,
                    permissions: Permissions::of(&permissions),
                })
                .collect();
            Some(scope)
        }
    };
    eprintln!(
        "refmd: waiting for a new device to ask to join this account (sign in to this account on it)"
    );
    let deadline = std::time::Instant::now() + ENROLLMENT_TIMEOUT.max(context.timeout);
    let prompt = loop {
        if std::time::Instant::now() >= deadline {
            return Err(CliError::new(
                ErrorKind::Offline,
                "no new device asked to join in time",
            ));
        }
        online.pump(Duration::from_secs(1))?;
        // The session answers requests as they arrive; a request is shown
        // once its new device revealed its nonce.
        let mut prompts = online.lock()?.enrollment_prompts(now())?;
        if let Some(prompt) = prompts.pop() {
            break prompt;
        }
    };
    let names = emoji_names(&prompt.emoji);
    let approved = match expected {
        Some(expected) => {
            let expected: Vec<String> = expected
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|word| !word.is_empty())
                .map(|word| word.to_ascii_lowercase().replace('_', "-"))
                .collect();
            expected.join(" ") == names
        }
        None => {
            eprintln!(
                "refmd: \"{}\" asks to join this account (the name is not verified).",
                prompt.description
            );
            eprint!(
                "refmd: does the new device show these emoji, in this order?\n\n  {names}\n\n[y/N] "
            );
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            matches!(answer.trim(), "y" | "Y" | "yes" | "Yes")
        }
    };
    let device = prompt.device;
    if !approved {
        online.lock()?.deny_enrollment(prompt.request, now())?;
        online.session().changed();
        warnings.extend(online.sync()?);
        return Err(CliError::failure(format!(
            "the emoji did not match; the device @{} was denied. If you did not ask to add a \
             device, someone else may have your sign-in: sign out all devices and change how you \
             sign in",
            encode_id(&device)
        )));
    }
    let access = match &scope {
        Some(scope) => refmd_engine::DeviceAccess::Limited(scope.clone()),
        None => refmd_engine::DeviceAccess::Full,
    };
    online
        .lock()?
        .approve_enrollment(prompt.request, &prompt.emoji, access, now())?;
    online.session().changed();
    warnings.extend(online.sync()?);
    let kind = if scope.is_some() {
        "restricted"
    } else {
        "full"
    };
    let mut report = Report {
        text: format!(
            "Added the device @{} with {} access",
            encode_id(&device),
            if scope.is_some() { "limited" } else { "full" }
        ),
        json: json!({ "device": encode_id(&device), "kind": kind }),
        ..Report::default()
    };
    report.warnings = warnings;
    Ok(report)
}

/// `account create`.
fn create_account(context: &Context, browser: &Browser) -> Result<Report, CliError> {
    let signed_in = sign_in(context, browser)?;
    let server = signed_in.server().origin();
    if signed_in.has_account_here() {
        return Err(CliError::failure(
            "the account already exists on this device",
        ));
    }
    let (session, recovery_key) = signed_in.create_account(now())?;
    let account = session.account();
    let mut online = Online::new(session, context.timeout)?;
    let warnings = online.sync()?;
    let mut report = Report {
        text: format!(
            "Created account @{} on {server}.\n\n\
             Recovery key, shown only now. Write it down and keep it safe; it is needed to\n\
             add devices without this one and to recover the account:\n\n  {}\n",
            encode_id(&account),
            recovery_key.as_str()
        ),
        json: json!({
            "server": server,
            "account": encode_id(&account),
            "recovery_key": recovery_key.as_str(),
        }),
        ..Report::default()
    };
    report.warnings = warnings;
    Ok(report)
}

/// `device revoke DEVICE [--recovery-key KEY]`.
fn device_revoke(
    context: &Context,
    device_str: &str,
    recovery_key: Option<&str>,
) -> Result<Report, CliError> {
    use base64ct::{Base64UrlUnpadded, Encoding as _};
    let raw = device_str.strip_prefix('@').unwrap_or(device_str);
    let device_id = Base64UrlUnpadded::decode_vec(raw)
        .ok()
        .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())
        .map(refmd_protocol::wire::Id)
        .ok_or_else(|| CliError::usage(format!("invalid device id: {device_str}")))?;
    let mut online = context.open_online(&context.profile()?)?;
    let mut warnings = online.sync()?;
    online
        .lock()?
        .revoke_device(device_id, recovery_key, now())?;
    warnings.extend(online.sync()?);
    let mut report = Report::new(
        format!("Revoked device @{}", encode_id(&device_id)),
        json!({ "device": encode_id(&device_id), "revoked": true }),
    );
    report.warnings = warnings;
    Ok(report)
}

/// `account usage`.
fn account_usage(context: &Context) -> Result<Report, CliError> {
    let online = context.open_online(&context.profile()?)?;
    let api = online.api();
    let usage = run_blocking(api.account_usage())
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(CliError::failure)?;
    let mut lines = vec![match usage.account_bytes_limit {
        Some(limit) => format!("Account: {} / {} bytes", usage.account_bytes_used, limit),
        None => format!("Account: {} bytes", usage.account_bytes_used),
    }];
    for ws in &usage.workspaces {
        lines.push(format!("  @{}\t{} bytes", ws.workspace, ws.bytes_used));
    }
    Ok(Report::new(
        lines.join("\n"),
        serde_json::to_value(&usage).unwrap_or_default(),
    ))
}

/// `account sign-out-everywhere --yes`.
fn account_sign_out_everywhere(context: &Context, yes: bool) -> Result<Report, CliError> {
    if !yes {
        return Err(CliError::usage(
            "pass --yes to sign out every device and delete local data",
        ));
    }
    let profile = context.profile()?;
    let online = context.open_online(&profile)?;
    let api = online.api();
    run_blocking(api.sign_out_everywhere())
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(|e| CliError::failure(e.to_string()))?;
    drop(online);
    let _ = refmd_engine::session::remove_local_data(&context.options, &profile);
    Ok(Report::new(
        "Signed out everywhere and removed local data.",
        json!({ "signed_out_everywhere": true }),
    ))
}

/// `account delete`.
fn account_delete(
    context: &Context,
    send_code: bool,
    password: Option<&str>,
    code: Option<&str>,
    yes: bool,
) -> Result<Report, CliError> {
    let profile = context.profile()?;
    let online = context.open_online(&profile)?;
    let api = online.api();
    if send_code {
        run_blocking(api.send_delete_account_code())
            .map_err(|e| CliError::failure(e.to_string()))?
            .map_err(CliError::failure)?;
        return Ok(Report::new(
            "Verification code sent to your email address.",
            json!({ "code_sent": true }),
        ));
    }
    if !yes {
        return Err(CliError::usage(
            "pass --yes together with --password or --code to permanently delete your account",
        ));
    }
    if password.is_none() && code.is_none() {
        return Err(CliError::usage(
            "give --password or --code (use --send-code first to email a verification code)",
        ));
    }
    run_blocking(api.delete_account(password, code))
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(CliError::failure)?;
    drop(online);
    let _ = refmd_engine::session::remove_local_data(&context.options, &profile);
    Ok(Report::new(
        "Account permanently deleted and local data removed.",
        json!({ "deleted": true }),
    ))
}

/// `logout`.
fn logout(context: &Context, force: bool) -> Result<Report, CliError> {
    let profile = context.profile()?;
    let waiting = context
        .open_offline(&profile)
        .and_then(|offline| Ok(offline.lock()?.scopes_with_outbox()?.len()))
        .unwrap_or(0);
    if waiting > 0 && !force {
        return Err(CliError::usage(
            "changes on this device have not been sent; run `refmd sync` first, or use --force to delete them",
        ));
    }
    resume(context.options.clone(), &profile)?.sign_out()?;
    Ok(Report {
        text: format!(
            "Signed out of {} and deleted this device's data",
            profile.server
        ),
        json: json!({ "server": profile.server, "account": encode_id(&profile.account) }),
        ..Report::default()
    })
}

/// `status`.
fn status(context: &Context) -> Result<Report, CliError> {
    let profiles = context.options.paths.profiles();
    if profiles.is_empty() {
        return Ok(Report {
            text: "Not signed in".into(),
            json: json!({ "profiles": [] }),
            ..Report::default()
        });
    }
    let mut lines = Vec::new();
    let mut entries = Vec::new();
    for (index, profile) in profiles.iter().enumerate() {
        let details = context.open_offline(profile).and_then(|offline| {
            let engine = offline.lock()?;
            let added = engine.is_full_device()? || engine.is_restricted_device()?;
            let (access, device) = commands::device_access(&engine);
            Ok((
                engine.workspaces()?.len(),
                engine.scopes_with_outbox()?.len(),
                added,
                access,
                device,
            ))
        });
        let current = if index == 0 { " (default)" } else { "" };
        let mut entry = json!({
            "server": profile.server,
            "account": encode_id(&profile.account),
            "default": index == 0,
        });
        match details {
            Ok((workspaces, waiting, added, access, device)) => {
                let state = if added {
                    format!(
                        "{access}; {workspaces} workspace(s), {waiting} scope(s) with changes to send"
                    )
                } else {
                    "waiting to be added to the account; run `refmd login`".to_owned()
                };
                lines.push(format!(
                    "{} @{}{current}: {state}",
                    profile.server,
                    encode_id(&profile.account)
                ));
                entry["workspaces"] = json!(workspaces);
                entry["waiting_scopes"] = json!(waiting);
                entry["added"] = json!(added);
                if added {
                    entry["device"] = device;
                }
            }
            Err(error) => {
                lines.push(format!(
                    "{} @{}{current}: {error}",
                    profile.server,
                    encode_id(&profile.account)
                ));
                entry["error"] = json!(error.message);
            }
        }
        entries.push(entry);
    }
    Ok(Report {
        text: lines.join("\n"),
        json: json!({ "profiles": entries }),
        ..Report::default()
    })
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
            Ok(warnings) => print_warnings(&warnings),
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
    eprintln!(
        "refmd: serving the Model Context Protocol on standard input and output as a {device}"
    );
    let stdin = std::io::stdin().lock();
    let stdout = std::io::stdout().lock();
    mcp::Server::new_with_name(&mut *remote, access, options.name.clone()).serve(stdin, stdout)?;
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

fn resolve_workspace_flags(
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
    use refmd_engine::session::{AuthError, SessionError};
    match error {
        SessionError::Auth(AuthError::SignedOut) => {
            CliError::signed_out("the sign-in has expired; run `refmd login`")
        }
        SessionError::Engine(refmd_engine::Error::Refused(_)) => {
            CliError::failure("you are not allowed to publish in this workspace")
        }
        SessionError::Auth(AuthError::Http(error)) => {
            CliError::new(ErrorKind::Offline, error.to_string())
        }
        other => CliError::failure(other.to_string()),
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
}
