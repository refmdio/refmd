//! Authentication, enrollment, device management, account lifecycle, and
//! status commands for the RefMD CLI.

use std::io::IsTerminal;
use std::time::Duration;

use refmd_engine::session::auth::encode_id;
use refmd_engine::session::{SignIn, resume, run_blocking};
use refmd_protocol::account::ScopeEntry;
use refmd_protocol::authorization::{Permission, Permissions};
use serde_json::{Value, json};

use crate::cli::Browser;
use crate::commands::{Report, now};
use crate::error::{CliError, ErrorKind};
use crate::remote::{Online, Remote};
use crate::{Context, browser, commands, path, resolve_workspace_flags};

/// Opens `url` in the system browser, or tells the user to.
pub(crate) fn open_browser(url: &str, browser: &Browser) {
    eprintln!("refmd: [1/2] allow account connection in your browser:\n\n  {url}\n");
    if browser.no_browser {
        return;
    }
    let opened = browser::open(url);
    if !opened {
        eprintln!("refmd: could not open a browser; open the address above yourself");
    }
}

fn sign_in_with(
    context: &Context,
    open_url: impl FnOnce(&str),
) -> Result<refmd_engine::session::SignedIn, CliError> {
    let server = context.server_to_sign_in()?;
    let sign_in = SignIn::begin(context.options.clone(), server)?;
    open_url(sign_in.url());
    Ok(run_blocking(sign_in.finish())??)
}

fn sign_in(
    context: &Context,
    browser: &Browser,
) -> Result<refmd_engine::session::SignedIn, CliError> {
    sign_in_with(context, |url| open_browser(url, browser))
}

/// How long the user has to approve this device on another device.
const ENROLLMENT_TIMEOUT: Duration = Duration::from_secs(600);

/// `login`.
pub(crate) fn login(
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
pub(crate) struct RestrictedScope {
    pub(crate) workspaces: Vec<String>,
    pub(crate) edit: bool,
    pub(crate) delete: bool,
    pub(crate) read_only: bool,
}

/// The names of seven emoji, as a terminal shows them: "dog cat lion …".
pub(crate) fn emoji_names(emoji: &[u8; 7]) -> String {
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
pub(crate) fn device_list(context: &Context) -> Result<Report, CliError> {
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
pub(crate) fn device_add(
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
            let mut permissions = Vec::new();
            if !restricted.read_only {
                permissions.push(Permission::Comment);
                if restricted.edit {
                    permissions.push(Permission::Edit);
                }
                if restricted.delete {
                    permissions.push(Permission::Delete);
                }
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
pub(crate) fn create_account(context: &Context, browser: &Browser) -> Result<Report, CliError> {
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
pub(crate) fn device_revoke(
    context: &Context,
    device_str: &str,
    recovery_key: Option<&str>,
) -> Result<Report, CliError> {
    let device_id = path::parse_id(device_str)?;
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
pub(crate) fn account_usage(context: &Context) -> Result<Report, CliError> {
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
pub(crate) fn account_sign_out_everywhere(
    context: &Context,
    yes: bool,
) -> Result<Report, CliError> {
    if !yes {
        return Err(CliError::usage(
            "pass --yes to sign out every device and delete local data",
        ));
    }
    let profile = context.profile()?;
    let online = context.open_online(&profile)?;
    let api = online.api();
    run_blocking(api.sign_out_everywhere())??;
    drop(online);
    let _ = refmd_engine::session::remove_local_data(&context.options, &profile);
    Ok(Report::new(
        "Signed out everywhere and removed local data.",
        json!({ "signed_out_everywhere": true }),
    ))
}

/// `account delete`.
pub(crate) fn account_delete(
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
pub(crate) fn logout(context: &Context, force: bool) -> Result<Report, CliError> {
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
pub(crate) fn status(context: &Context) -> Result<Report, CliError> {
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

/// `account handle [--set LOCALPART]`.
pub(crate) fn account_handle(context: &Context, set: Option<&str>) -> Result<Report, CliError> {
    let profile = context.profile()?;
    let mut online = context.open_online(&profile)?;
    let mut warnings = online.sync()?;
    let api = online.session().api();

    if let Some(localpart) = set {
        let full = run_blocking(api.claim_handle(localpart))
            .map_err(|e| CliError::failure(e.to_string()))?
            .map_err(|e| CliError::failure(e.to_string()))?;
        if !online.lock()?.is_full_device()? {
            warnings.push(
                "handle claimed on server, but signed HomeServerRecord was not written; run from a full device to publish your home server in your AccountLog"
                    .to_owned(),
            );
        } else {
            online.session().changed();
            warnings.extend(online.sync()?);
        }
        let mut report = Report::new(
            format!("Handle set to {full}"),
            json!({ "full_handle": full }),
        );
        report.warnings = warnings;
        return Ok(report);
    }

    let info = run_blocking(api.account_handle())
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(|e| CliError::failure(e.to_string()))?;
    let text = match &info.full_handle {
        Some(handle) => format!("{handle} (federation: {})", info.federation_enabled),
        None => format!(
            "No handle set on {} (run `refmd account handle --set <name>`)",
            info.server_name
        ),
    };
    let mut report = Report::new(text, serde_json::to_value(&info).unwrap_or_default());
    report.warnings = warnings;
    Ok(report)
}

/// `account invites` — lists pending Stage-1 federated invitations.
pub(crate) fn account_invites(context: &Context) -> Result<Report, CliError> {
    let profile = context.profile()?;
    let online = context.open_online(&profile)?;
    let api = online.session().api();
    let invites = run_blocking(api.list_federated_invites())
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(|e| CliError::failure(e.to_string()))?;
    let text = if invites.is_empty() {
        "No pending federated invitations".to_owned()
    } else {
        invites
            .iter()
            .map(|inv| {
                format!(
                    "{}\tworkspace=@{}\tfrom=@{} ({})\texpires={}",
                    inv.id, inv.workspace, inv.inviter_account, inv.inviter_server, inv.expires_at
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(Report::new(
        text,
        serde_json::to_value(&invites).unwrap_or_default(),
    ))
}

/// `account accept-invite ID`.
pub(crate) fn account_accept_invite(context: &Context, id: &str) -> Result<Report, CliError> {
    let profile = context.profile()?;
    let mut online = context.open_online(&profile)?;
    let mut warnings = online.sync()?;
    let api = online.session().api();
    let invites = run_blocking(api.list_federated_invites())
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(|e| CliError::failure(e.to_string()))?;
    let invite = invites
        .into_iter()
        .find(|inv| inv.id == id)
        .ok_or_else(|| CliError::not_found(format!("no pending invitation with id {id:?}")))?;
    let workspace = run_blocking(api.accept_federated_invite_b64(&invite.id, &invite.invite))
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(|e| CliError::failure(e.to_string()))?;
    online.session().changed();
    warnings.extend(online.sync()?);
    let mut report = Report::new(
        format!(
            "Accepted invitation {} and joined workspace @{}",
            invite.id,
            encode_id(&workspace)
        ),
        json!({
            "id": invite.id,
            "workspace": encode_id(&workspace),
            "accepted": true,
        }),
    );
    report.warnings = warnings;
    Ok(report)
}

/// `account decline-invite ID`.
pub(crate) fn account_decline_invite(context: &Context, id: &str) -> Result<Report, CliError> {
    let profile = context.profile()?;
    let online = context.open_online(&profile)?;
    let api = online.session().api();
    run_blocking(api.decline_federated_invite(id))
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(|e| CliError::failure(e.to_string()))?;
    Ok(Report::new(
        format!("Declined invitation {id}"),
        json!({ "id": id, "declined": true }),
    ))
}

/// `workspace invite WORKSPACE TARGET [--role ROLE]`.
pub(crate) fn workspace_invite(
    context: &Context,
    workspace_str: &str,
    target_str: &str,
    role_name: &str,
) -> Result<Report, CliError> {
    let target = refmd_engine::InviteTarget::parse(target_str).ok_or_else(|| {
        CliError::usage(format!(
            "invalid invite target {target_str:?}; expected an email address or @localpart:server handle"
        ))
    })?;
    let parsed = crate::path::Path::parse(workspace_str)?;
    if !parsed.items.is_empty() {
        return Err(CliError::usage("give a workspace name or @id"));
    }

    let profile = context.profile()?;
    let mut online = context.open_online(&profile)?;
    let mut warnings = online.sync()?;
    let (workspace, role_id, resolved_role_name) = {
        let engine = online.lock()?;
        let workspace = crate::path::resolve_workspace(&engine, &parsed.workspace)?;
        let roles = engine.roles(workspace)?;
        let (role_id, name, _) = roles
            .into_iter()
            .find(|(_, name, _)| name.eq_ignore_ascii_case(role_name))
            .ok_or_else(|| CliError::not_found(format!("no role named {role_name:?}")))?;
        (workspace, role_id, name)
    };
    let api = online.session().api();

    let (canonical, is_federated, home_server) = match target {
        refmd_engine::InviteTarget::Email(email) => (email, false, None),
        refmd_engine::InviteTarget::FederatedHandle(handle) => {
            let hs = handle.server_name.clone();
            (handle.to_canonical(), true, Some(hs))
        }
    };

    let outcome = run_blocking(api.invite(&canonical, workspace, role_id))
        .map_err(|e| CliError::failure(e.to_string()))?
        .map_err(|e| CliError::failure(e.to_string()))?;
    match outcome {
        refmd_engine::session::api::Invited::Account(account) => {
            let (already_member, identity_changed) = {
                let engine = online.lock()?;
                let member = engine
                    .members(workspace)?
                    .iter()
                    .any(|member| member.account == account);
                let changed = !is_federated
                    && engine
                        .other_account_for_email(&canonical, account)
                        .is_some();
                (member, changed)
            };
            if already_member || is_federated {
                let mut report = Report::new(
                    format!("{canonical} (@{}) is already a member", encode_id(&account)),
                    json!({ "target": canonical, "account": encode_id(&account), "role": resolved_role_name, "status": "already_member" }),
                );
                report.warnings = warnings;
                return Ok(report);
            }
            if identity_changed {
                warnings.push(format!(
                    "Note: {canonical} now belongs to a different account identity key than before."
                ));
            }
            online.lock()?.add_member_by_address(
                workspace,
                account,
                canonical.trim(),
                role_id,
                now(),
            )?;
            online.session().changed();
            warnings.extend(online.sync()?);
            let mut report = Report::new(
                format!(
                    "Added {canonical} (@{}) as {resolved_role_name}",
                    encode_id(&account)
                ),
                json!({ "target": canonical, "account": encode_id(&account), "role": resolved_role_name, "status": "added" }),
            );
            report.warnings = warnings;
            Ok(report)
        }
        refmd_engine::session::api::Invited::Pending => {
            let mut report = if let Some(hs) = home_server {
                Report::new(
                    format!("Sent federated invitation to {canonical} as {resolved_role_name}"),
                    json!({
                        "target": canonical,
                        "home_server": hs,
                        "role": resolved_role_name,
                        "status": "invited"
                    }),
                )
            } else {
                Report::new(
                    format!("Invited {canonical} as {resolved_role_name} (pending sign-up)"),
                    json!({ "target": canonical, "role": resolved_role_name, "status": "pending" }),
                )
            };
            report.warnings = warnings;
            Ok(report)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;
    use crate::commands::write;
    use crate::testing::{empty_context, temp_context};

    #[test]
    fn emoji_names_wraps_indices_and_formats_seven_words() {
        let names = emoji_names(&[0, 1, 63, 64, 65, 128, 255]);
        let words: Vec<&str> = names.split(' ').collect();
        assert_eq!(words.len(), 7);
        assert!(!names.contains('_'));
        // Index 64 wraps to 0.
        assert_eq!(words[0], words[3]);
        assert_eq!(words[1], words[4]);
    }

    #[test]
    fn open_browser_no_browser_does_not_launch_os_browser() {
        open_browser(
            "https://refmd.example/oauth/authorize?state=test",
            &Browser { no_browser: true },
        );
    }

    #[test]
    fn status_and_device_list_handle_empty_signed_in_and_missing_key() {
        // Empty context -> "Not signed in".
        let (_dir, empty) = empty_context();
        let st_empty = status(&empty).unwrap();
        assert_eq!(st_empty.text, "Not signed in");
        assert_eq!(st_empty.json["profiles"], json!([]));

        // Signed-in context -> shows default profile, workspace count, and this device.
        let tc = temp_context();
        let st = status(&tc.context).unwrap();
        assert!(st.text.contains("(default)"));
        assert!(st.text.contains("1 workspace(s)"));
        assert_eq!(st.json["profiles"][0]["default"], true);
        assert_eq!(st.json["profiles"][0]["workspaces"], 1);
        assert_eq!(st.json["profiles"][0]["added"], true);

        let devices = device_list(&tc.context).unwrap();
        assert!(devices.text.contains("(this device)"));
        let arr = devices.json.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["this_device"], true);
        assert_eq!(arr[0]["full"], true);

        // Missing database key surfaces as an error entry on status().
        let server = refmd_engine::session::Server::parse(&tc.profile.server).unwrap();
        let key_name = refmd_engine::session::Paths::key_name(&server, &tc.profile.account);
        tc.context.options.keys.delete(&key_name).unwrap();
        let st_missing = status(&tc.context).unwrap();
        assert!(st_missing.json["profiles"][0]["error"].as_str().is_some());
    }

    #[test]
    fn logout_refuses_unsent_changes_without_force_and_succeeds_with_force() {
        let tc = temp_context();
        // Queue an offline document change so the outbox is non-empty.
        {
            let offline = tc.context.open_offline(&tc.profile).unwrap();
            write(&offline, "Notes/Unsent", "draft", false).unwrap();
        }
        let refused = logout(&tc.context, false).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Usage);
        assert!(refused.message.contains("not been sent"));

        // With --force, logout succeeds and clears local profile.
        let ok = logout(&tc.context, true).unwrap();
        assert!(ok.text.contains("Signed out of"));
        assert!(tc.context.options.paths.profiles().is_empty());
    }

    #[test]
    fn account_and_workspace_invite_validation_errors() {
        let tc = temp_context();

        // account_sign_out_everywhere requires --yes.
        assert_eq!(
            account_sign_out_everywhere(&tc.context, false)
                .unwrap_err()
                .kind,
            ErrorKind::Usage
        );

        // workspace_invite validates target syntax and workspace path.
        assert_eq!(
            workspace_invite(&tc.context, "Notes", "not-an-email-or-handle", "Editor")
                .unwrap_err()
                .kind,
            ErrorKind::Usage
        );
        assert_eq!(
            workspace_invite(&tc.context, "Notes/Doc", "alice@example.com", "Editor")
                .unwrap_err()
                .kind,
            ErrorKind::Usage
        );

        // account_delete requires --yes and either --password or --code.
        assert_eq!(
            account_delete(&tc.context, false, Some("pw"), None, false)
                .unwrap_err()
                .kind,
            ErrorKind::Usage
        );
        assert_eq!(
            account_delete(&tc.context, false, None, None, true)
                .unwrap_err()
                .kind,
            ErrorKind::Usage
        );
    }

    #[test]
    fn sign_in_loopback_validates_pkce_state_and_handles_access_denied() {
        let (_dir, mut ctx) = empty_context();
        ctx.server = Some("https://refmd.example".into());

        // Drive the real local loopback listener started by `SignIn::begin`
        // without launching any OS browser.
        let err = match sign_in_with(&ctx, |auth_url| {
            let parsed = url::Url::parse(auth_url).unwrap();
            let params: std::collections::BTreeMap<String, String> = parsed
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            assert_eq!(
                params.get("code_challenge_method").map(String::as_str),
                Some("S256")
            );
            assert!(params.get("code_challenge").is_some_and(|c| c.len() >= 40));
            let state = params.get("state").cloned().unwrap();
            let redirect = url::Url::parse(params.get("redirect_uri").unwrap()).unwrap();
            let host = redirect.host_str().unwrap().to_owned();
            let port = redirect.port().unwrap();
            let path = redirect.path().to_owned();

            // Send an OAuth access_denied callback to the loopback listener on a worker thread.
            std::thread::spawn(move || {
                let mut stream = std::net::TcpStream::connect((host.as_str(), port)).unwrap();
                let req = format!(
                    "GET {path}?error=access_denied&state={state} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(req.as_bytes()).unwrap();
                let mut resp = String::new();
                let _ = stream.read_to_string(&mut resp);
            });
        }) {
            Ok(_) => panic!("expected OAuth access_denied failure"),
            Err(err) => err,
        };
        assert_eq!(err.kind, ErrorKind::Failure);
    }
}
