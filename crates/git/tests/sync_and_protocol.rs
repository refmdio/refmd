use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use base64ct::{Base64, Encoding as _};
use refmd_git::config::{Config, Data, FileState, Settings, State, credential_name};
use refmd_git::error::GitError;
use refmd_git::host::{
    DocumentInfo, FolderInfo, Host, HostFuture, HttpRequest, HttpResponse, SshExecRequest,
    SshExecResponse, SshKeygenResult, parse_http_date,
};
use refmd_git::merge::{ConflictSide, has_conflict_markers};
use refmd_git::object::{self, Kind, MODE_FILE, Object, ObjectId, Signature, Store};
use refmd_git::pack;
use refmd_git::pkt::{self, Packet, Reader};
use refmd_git::protocol::{Auth, Depth, Remote};
use refmd_git::sync::{
    Outcome, SyncMode, SyncOptions, config as resolve_config, inspect_workspace,
    resolve_document_conflict, synchronize, synchronize_with, try_inspect_workspace,
};
use refmd_git::tree;
use serde_json::{Value, json};

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match Pin::as_mut(&mut future).poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("in-memory test future unexpectedly yielded Pending"),
    }
}

// ============================================================================
// Reusable In-Memory Git Smart-HTTP + SSH Remote & RefMD Workspace Host
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProtocolVersion {
    V2,
    V0,
}

#[derive(Clone, Debug)]
enum RemoteFault {
    None,
    HttpStatus(u16),
    BadContentType,
    MissingServiceFlush,
    UnexpectedAdvPacket,
    UnexpectedLsRefsDelimiter,
    ErrOnFetch(String),
    MissingPackfile,
    CorruptPackfile,
    NgPushRef(String),
    UnpackFail(String),
    IncompletePushReport,
    SshExitError { status: u32, stderr: String },
    MissingSshAdvFlush,
}

struct InMemoryRemote {
    store: Store,
    refs: BTreeMap<String, ObjectId>,
    protocol: ProtocolVersion,
    side_band_64k: bool,
    report_status: bool,
    shallow: bool,
    deepen_since: bool,
    object_format: String,
    required_auth: Auth,
    server_date: Option<String>,
    fault: RemoteFault,
    /// If > 0, simulates a concurrent remote commit arriving right before
    /// `git-receive-pack` checks the branch tip, causing push rejection.
    race_commits_remaining: usize,
    /// Recorded request log for assertions.
    http_requests: Vec<(String, String)>,
    ssh_requests: Vec<(&'static str, bool)>,
    fetch_count: usize,
}

impl Default for InMemoryRemote {
    fn default() -> Self {
        Self {
            store: Store::new(),
            refs: BTreeMap::new(),
            protocol: ProtocolVersion::V2,
            side_band_64k: true,
            report_status: true,
            shallow: true,
            deepen_since: true,
            object_format: "sha1".into(),
            required_auth: Auth::None,
            server_date: Some("Fri, 04 Dec 2026 14:50:38 GMT".into()),
            fault: RemoteFault::None,
            race_commits_remaining: 0,
            http_requests: Vec::new(),
            ssh_requests: Vec::new(),
            fetch_count: 0,
        }
    }
}

impl InMemoryRemote {
    /// Replaces the entire tree on `branch` with `files` (UTF-8 or binary) and commits it.
    fn commit_bytes(
        &mut self,
        branch: &str,
        files: &[(&str, &[u8])],
        message: &str,
        time: i64,
    ) -> ObjectId {
        let mut created = Vec::new();
        let mut file_map = BTreeMap::new();
        for (path, bytes) in files {
            let blob = Object::new(Kind::Blob, bytes.to_vec());
            let id = blob.id();
            created.push(blob);
            file_map.insert((*path).to_owned(), (MODE_FILE.to_owned(), id));
        }
        let root_tree =
            tree::write(&self.store, None, "", &file_map, &mut created).expect("write remote tree");
        let ref_name = format!("refs/heads/{branch}");
        let parents: Vec<ObjectId> = self.refs.get(&ref_name).copied().into_iter().collect();
        let commit = Object::new(
            Kind::Commit,
            object::encode_commit(
                root_tree,
                &parents,
                &Signature {
                    name: "Remote Author".into(),
                    email: "remote@example.com".into(),
                    time,
                },
                message,
            ),
        );
        let commit_id = commit.id();
        created.push(commit);
        for obj in created {
            self.store.insert(obj.id(), obj);
        }
        self.refs.insert(ref_name, commit_id);
        commit_id
    }

    fn commit_text(
        &mut self,
        branch: &str,
        files: &[(&str, &str)],
        message: &str,
        time: i64,
    ) -> ObjectId {
        let raw: Vec<(&str, &[u8])> = files.iter().map(|(p, t)| (*p, t.as_bytes())).collect();
        self.commit_bytes(branch, &raw, message, time)
    }

    /// Reads all files under `folder` at the current tip of `branch`.
    fn files_at(&self, branch: &str, folder: &str) -> BTreeMap<String, Vec<u8>> {
        let ref_name = format!("refs/heads/{branch}");
        let Some(&tip) = self.refs.get(&ref_name) else {
            return BTreeMap::new();
        };
        let commit_obj = self.store.get(&tip).expect("tip commit in store");
        let parsed = object::parse_commit(&commit_obj.data).expect("parse commit");
        let files = tree::files(&self.store, parsed.tree, folder).expect("read tree files");
        files
            .into_iter()
            .map(|(path, (_, id))| {
                let data = self.store.get(&id).expect("blob in store").data.clone();
                (path, data)
            })
            .collect()
    }

    fn text_files_at(&self, branch: &str, folder: &str) -> BTreeMap<String, String> {
        self.files_at(branch, folder)
            .into_iter()
            .filter_map(|(path, bytes)| String::from_utf8(bytes).ok().map(|s| (path, s)))
            .collect()
    }

    fn branch_tip(&self, branch: &str) -> Option<ObjectId> {
        self.refs.get(&format!("refs/heads/{branch}")).copied()
    }

    fn check_auth(&self, headers: &[(String, String)]) -> bool {
        let auth_hdr = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .map(|(_, v)| v.as_str());
        match &self.required_auth {
            Auth::None => true,
            Auth::Bearer(tok) => auth_hdr == Some(format!("Bearer {tok}").as_str()),
            Auth::Basic { username, password } => {
                let expected = format!(
                    "Basic {}",
                    Base64::encode_string(format!("{username}:{password}").as_bytes())
                );
                auth_hdr == Some(expected.as_str())
            }
        }
    }

    fn v2_capabilities(&self) -> Vec<String> {
        let mut caps = vec!["agent=mock-git/1.0".to_owned(), "ls-refs=unborn".to_owned()];
        if self.shallow {
            caps.push("fetch=shallow".to_owned());
        } else {
            caps.push("fetch".to_owned());
        }
        caps.push(format!("object-format={}", self.object_format));
        caps
    }

    fn v0_upload_capabilities(&self) -> String {
        let mut caps = vec!["ofs-delta".to_owned(), "no-progress".to_owned()];
        if self.side_band_64k {
            caps.push("side-band-64k".to_owned());
        }
        if self.shallow {
            caps.push("shallow".to_owned());
        }
        if self.deepen_since {
            caps.push("deepen-since".to_owned());
        }
        caps.push(format!("object-format={}", self.object_format));
        caps.join(" ")
    }

    fn v0_receive_capabilities(&self) -> String {
        let mut caps = vec!["ofs-delta".to_owned()];
        if self.report_status {
            caps.push("report-status".to_owned());
        }
        if self.side_band_64k {
            caps.push("side-band-64k".to_owned());
        }
        caps.push(format!("object-format={}", self.object_format));
        caps.join(" ")
    }

    fn encode_v0_refs(&self, capabilities: &str) -> Vec<u8> {
        let mut out = Vec::new();
        if self.refs.is_empty() {
            pkt::line(
                &mut out,
                &format!("{} capabilities^{{}}\0{capabilities}", ObjectId::ZERO),
            );
        } else {
            for (idx, (name, id)) in self.refs.iter().enumerate() {
                if idx == 0 {
                    pkt::line(&mut out, &format!("{id} {name}\0{capabilities}"));
                } else {
                    pkt::line(&mut out, &format!("{id} {name}"));
                }
            }
        }
        pkt::flush(&mut out);
        out
    }

    fn encode_v2_adv(&self) -> Vec<u8> {
        let mut out = Vec::new();
        pkt::line(&mut out, "version 2");
        for cap in self.v2_capabilities() {
            pkt::line(&mut out, &cap);
        }
        pkt::flush(&mut out);
        out
    }

    /// Collects objects reachable from `want` respecting `deepen 1` or `deepen-since <ts>`.
    fn collect_pack_objects(
        &self,
        want: ObjectId,
        deepen_one: bool,
        deepen_since: Option<i64>,
    ) -> Vec<Object> {
        let mut visited: BTreeSet<ObjectId> = BTreeSet::new();
        let mut out: Vec<Object> = Vec::new();
        let mut commit_stack = vec![want];

        while let Some(cid) = commit_stack.pop() {
            if !visited.insert(cid) {
                continue;
            }
            let Some(obj) = self.store.get(&cid) else {
                continue;
            };
            out.push(obj.clone());
            if let Ok(parsed) = object::parse_commit(&obj.data) {
                self.collect_tree_objects(parsed.tree, &mut visited, &mut out);
                let include_parents = if deepen_one {
                    false // deepen 1 => only `want`, no parents
                } else if let Some(since) = deepen_since {
                    parsed.time >= since
                } else {
                    true
                };
                if include_parents {
                    for parent in parsed.parents {
                        if let Some(since) = deepen_since
                            && let Some(p_obj) = self.store.get(&parent)
                            && let Ok(p_commit) = object::parse_commit(&p_obj.data)
                            && p_commit.time < since
                        {
                            continue;
                        }
                        commit_stack.push(parent);
                    }
                }
            }
        }
        out
    }

    fn collect_tree_objects(
        &self,
        tree_id: ObjectId,
        visited: &mut BTreeSet<ObjectId>,
        out: &mut Vec<Object>,
    ) {
        if !visited.insert(tree_id) {
            return;
        }
        let Some(obj) = self.store.get(&tree_id) else {
            return;
        };
        out.push(obj.clone());
        if let Ok(entries) = object::parse_tree(&obj.data) {
            for entry in entries {
                if entry.is_tree() {
                    self.collect_tree_objects(entry.id, visited, out);
                } else if visited.insert(entry.id)
                    && let Some(blob) = self.store.get(&entry.id)
                {
                    out.push(blob.clone());
                }
            }
        }
    }

    fn handle_v2_command(&mut self, body: &[u8]) -> Vec<u8> {
        let mut reader = Reader::new(body);
        let mut command = String::new();
        let mut args = Vec::new();
        let mut in_args = false;
        while let Ok(Some(pkt)) = reader.next_packet() {
            match pkt {
                Packet::Data(payload) => {
                    let line = String::from_utf8_lossy(pkt::text(&payload)).into_owned();
                    if !in_args {
                        if let Some(cmd) = line.strip_prefix("command=") {
                            command = cmd.to_owned();
                        }
                    } else {
                        args.push(line);
                    }
                }
                Packet::Delimiter => in_args = true,
                Packet::Flush | Packet::ResponseEnd => break,
            }
        }

        let mut resp = Vec::new();
        match command.as_str() {
            "ls-refs" => {
                if matches!(self.fault, RemoteFault::UnexpectedLsRefsDelimiter) {
                    pkt::delimiter(&mut resp);
                    return resp;
                }
                let prefixes: Vec<&str> = args
                    .iter()
                    .filter_map(|a| a.strip_prefix("ref-prefix "))
                    .collect();
                for (name, id) in &self.refs {
                    if prefixes.is_empty() || prefixes.iter().any(|p| name.starts_with(p)) {
                        pkt::line(&mut resp, &format!("{id} {name}"));
                    }
                }
                pkt::flush(&mut resp);
            }
            "fetch" => {
                self.fetch_count += 1;
                match &self.fault {
                    RemoteFault::ErrOnFetch(msg) => {
                        pkt::line(&mut resp, &format!("ERR {msg}"));
                        pkt::flush(&mut resp);
                        return resp;
                    }
                    RemoteFault::MissingPackfile => {
                        pkt::line(&mut resp, "acknowledgments");
                        pkt::flush(&mut resp);
                        return resp;
                    }
                    _ => {}
                }
                let want = args
                    .iter()
                    .find_map(|a| a.strip_prefix("want "))
                    .and_then(|hex| ObjectId::from_hex(hex.as_bytes()).ok())
                    .expect("valid want in fetch");
                let deepen_one = args.iter().any(|a| a == "deepen 1");
                let deepen_since = args
                    .iter()
                    .find_map(|a| a.strip_prefix("deepen-since "))
                    .and_then(|s| s.parse::<i64>().ok());
                let pack_bytes = if matches!(self.fault, RemoteFault::CorruptPackfile) {
                    b"PACK\x00\x00\x00\x02truncated".to_vec()
                } else {
                    let objs = self.collect_pack_objects(want, deepen_one, deepen_since);
                    pack::write(&objs)
                };
                pkt::line(&mut resp, "packfile");
                pkt::data(&mut resp, b"\x02Counting objects: done\n");
                let mut banded = Vec::with_capacity(1 + pack_bytes.len());
                banded.push(1);
                banded.extend_from_slice(&pack_bytes);
                pkt::data(&mut resp, &banded);
                pkt::flush(&mut resp);
            }
            other => panic!("unexpected v2 command: {other}"),
        }
        resp
    }

    fn handle_v0_upload_pack(&mut self, body: &[u8]) -> Vec<u8> {
        self.fetch_count += 1;
        let mut resp = Vec::new();
        match &self.fault {
            RemoteFault::ErrOnFetch(msg) => {
                pkt::line(&mut resp, &format!("ERR {msg}"));
                pkt::flush(&mut resp);
                return resp;
            }
            RemoteFault::MissingPackfile => {
                pkt::flush(&mut resp);
                return resp;
            }
            _ => {}
        }
        let mut reader = Reader::new(body);
        let mut want = None;
        let mut deepen_one = false;
        let mut deepen_since = None;
        let mut use_sideband = false;
        while let Ok(Some(pkt)) = reader.next_packet() {
            if let Packet::Data(payload) = pkt {
                let line = String::from_utf8_lossy(pkt::text(&payload)).into_owned();
                if let Some(rest) = line.strip_prefix("want ") {
                    let mut parts = rest.split_whitespace();
                    if let Some(hex) = parts.next() {
                        want = ObjectId::from_hex(hex.as_bytes()).ok();
                    }
                    if parts.any(|c| c == "side-band-64k") {
                        use_sideband = true;
                    }
                } else if line == "deepen 1" {
                    deepen_one = true;
                } else if let Some(ts) = line.strip_prefix("deepen-since ") {
                    deepen_since = ts.parse::<i64>().ok();
                }
            }
        }
        let want = want.expect("want in v0 upload-pack");
        let pack_bytes = if matches!(self.fault, RemoteFault::CorruptPackfile) {
            b"PACK\x00\x00\x00\x02bad".to_vec()
        } else {
            let objs = self.collect_pack_objects(want, deepen_one, deepen_since);
            pack::write(&objs)
        };
        pkt::line(&mut resp, "NAK");
        if use_sideband {
            let mut banded = Vec::with_capacity(1 + pack_bytes.len());
            banded.push(1);
            banded.extend_from_slice(&pack_bytes);
            pkt::data(&mut resp, &banded);
            pkt::flush(&mut resp);
        } else {
            resp.extend_from_slice(&pack_bytes);
        }
        resp
    }

    fn handle_receive_pack(&mut self, body: &[u8]) -> Vec<u8> {
        let mut reader = Reader::new(body);
        let mut cmd_line = String::new();
        while let Ok(Some(pkt)) = reader.next_packet() {
            match pkt {
                Packet::Data(payload) => {
                    cmd_line = String::from_utf8_lossy(pkt::text(&payload)).into_owned();
                }
                Packet::Flush => break,
                _ => {}
            }
        }
        let (cmd_part, caps_part) = cmd_line.split_once('\0').unwrap_or((&cmd_line, ""));
        let use_sideband = caps_part.split_whitespace().any(|c| c == "side-band-64k");
        let parts: Vec<&str> = cmd_part.split_whitespace().collect();
        let old = ObjectId::from_hex(parts[0].as_bytes()).expect("old oid");
        let new = ObjectId::from_hex(parts[1].as_bytes()).expect("new oid");
        let ref_name = parts[2];

        let mut report = Vec::new();
        match &self.fault {
            RemoteFault::UnpackFail(reason) => {
                pkt::line(&mut report, &format!("unpack {reason}"));
                pkt::flush(&mut report);
            }
            RemoteFault::NgPushRef(reason) => {
                pkt::line(&mut report, "unpack ok");
                pkt::line(&mut report, &format!("ng {ref_name} {reason}"));
                pkt::flush(&mut report);
            }
            RemoteFault::IncompletePushReport => {
                pkt::line(&mut report, "unpack ok");
                pkt::flush(&mut report);
            }
            _ => {
                if self.race_commits_remaining > 0 {
                    self.race_commits_remaining -= 1;
                    // Advance remote branch concurrently so this push fails with non-fast-forward!
                    let branch = ref_name.strip_prefix("refs/heads/").unwrap_or(ref_name);
                    let mut current = self.files_at(branch, "");
                    let race_file = format!("Race-{}.md", self.race_commits_remaining);
                    current.insert(race_file, b"Concurrent remote note\n".to_vec());
                    let refs_slice: Vec<(&str, &[u8])> = current
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_slice()))
                        .collect();
                    let next_time = 1_700_000_900 - self.race_commits_remaining as i64 * 10;
                    self.commit_bytes(branch, &refs_slice, "Concurrent remote commit\n", next_time);
                    pkt::line(&mut report, "unpack ok");
                    pkt::line(&mut report, &format!("ng {ref_name} non-fast-forward"));
                    pkt::flush(&mut report);
                } else {
                    let current_tip = self.refs.get(ref_name).copied().unwrap_or(ObjectId::ZERO);
                    if current_tip != old {
                        pkt::line(&mut report, "unpack ok");
                        pkt::line(&mut report, &format!("ng {ref_name} non-fast-forward"));
                        pkt::flush(&mut report);
                    } else {
                        let incoming = pack::read(reader.rest()).expect("valid incoming pack");
                        self.store.extend(incoming);
                        self.refs.insert(ref_name.to_owned(), new);
                        pkt::line(&mut report, "unpack ok");
                        pkt::line(&mut report, &format!("ok {ref_name}"));
                        pkt::flush(&mut report);
                    }
                }
            }
        }

        if use_sideband {
            let mut out = Vec::new();
            let mut banded = Vec::with_capacity(1 + report.len());
            banded.push(1);
            banded.extend_from_slice(&report);
            pkt::data(&mut out, &banded);
            pkt::flush(&mut out);
            out
        } else {
            report
        }
    }

    fn handle_http(&mut self, request: &HttpRequest) -> HttpResponse {
        self.http_requests
            .push((request.method.to_owned(), request.url.clone()));
        let mut headers = Vec::new();
        if let Some(date) = &self.server_date {
            headers.push(("Date".into(), date.clone()));
        }
        if !self.check_auth(&request.headers) {
            return HttpResponse {
                status: 401,
                headers,
                body: Vec::new(),
            };
        }
        if let RemoteFault::HttpStatus(code) = self.fault {
            return HttpResponse {
                status: code,
                headers,
                body: Vec::new(),
            };
        }

        if request.method == "GET" && request.url.contains("info/refs?service=") {
            let service = request
                .url
                .split("service=")
                .nth(1)
                .expect("service query param");
            let ct = if matches!(self.fault, RemoteFault::BadContentType) {
                "text/html; charset=utf-8".to_owned()
            } else {
                format!("application/x-{service}-advertisement")
            };
            headers.push(("Content-Type".into(), ct));
            let mut body = Vec::new();
            pkt::line(&mut body, &format!("# service={service}"));
            if !matches!(self.fault, RemoteFault::MissingServiceFlush) {
                pkt::flush(&mut body);
            }
            if matches!(self.fault, RemoteFault::UnexpectedAdvPacket) {
                pkt::delimiter(&mut body);
                return HttpResponse {
                    status: 200,
                    headers,
                    body,
                };
            }
            let wants_v2 = request
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("git-protocol") && v.contains("version=2"));
            if service == "git-upload-pack" && wants_v2 && self.protocol == ProtocolVersion::V2 {
                body.extend_from_slice(&self.encode_v2_adv());
            } else if service == "git-upload-pack" {
                let caps = self.v0_upload_capabilities();
                body.extend_from_slice(&self.encode_v0_refs(&caps));
            } else {
                let caps = self.v0_receive_capabilities();
                body.extend_from_slice(&self.encode_v0_refs(&caps));
            }
            return HttpResponse {
                status: 200,
                headers,
                body,
            };
        }

        if request.method == "POST" && request.url.ends_with("/git-upload-pack") {
            let req_body = request.body.as_deref().unwrap_or_default();
            let wants_v2 = request
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("git-protocol") && v.contains("version=2"));
            let resp_body = if wants_v2 && self.protocol == ProtocolVersion::V2 {
                self.handle_v2_command(req_body)
            } else {
                self.handle_v0_upload_pack(req_body)
            };
            headers.push((
                "Content-Type".into(),
                "application/x-git-upload-pack-result".into(),
            ));
            return HttpResponse {
                status: 200,
                headers,
                body: resp_body,
            };
        }

        if request.method == "POST" && request.url.ends_with("/git-receive-pack") {
            let req_body = request.body.as_deref().unwrap_or_default();
            let resp_body = self.handle_receive_pack(req_body);
            headers.push((
                "Content-Type".into(),
                "application/x-git-receive-pack-result".into(),
            ));
            return HttpResponse {
                status: 200,
                headers,
                body: resp_body,
            };
        }

        HttpResponse {
            status: 404,
            headers,
            body: Vec::new(),
        }
    }

    fn handle_ssh(&mut self, request: &SshExecRequest) -> SshExecResponse {
        self.ssh_requests
            .push((request.service, request.protocol_v2));
        if let RemoteFault::SshExitError { status, stderr } = &self.fault {
            return SshExecResponse {
                stdout: Vec::new(),
                stderr: stderr.clone(),
                exit_status: *status,
            };
        }
        if matches!(self.fault, RemoteFault::MissingSshAdvFlush) {
            let mut out = Vec::new();
            pkt::line(&mut out, "version 2");
            return SshExecResponse {
                stdout: out,
                stderr: String::new(),
                exit_status: 0,
            };
        }
        if matches!(self.fault, RemoteFault::UnexpectedAdvPacket) {
            let mut out = Vec::new();
            pkt::delimiter(&mut out);
            return SshExecResponse {
                stdout: out,
                stderr: String::new(),
                exit_status: 0,
            };
        }

        let mut stdout = Vec::new();
        match request.service {
            "git-upload-pack" => {
                if request.protocol_v2 && self.protocol == ProtocolVersion::V2 {
                    stdout.extend_from_slice(&self.encode_v2_adv());
                    if !request.stdin.is_empty() && request.stdin != b"0000" {
                        stdout.extend_from_slice(&self.handle_v2_command(&request.stdin));
                    }
                } else {
                    let caps = self.v0_upload_capabilities();
                    stdout.extend_from_slice(&self.encode_v0_refs(&caps));
                    // If stdin contains a `want`, also append the v0 packfile response.
                    if request.stdin.windows(5).any(|w| w == b"want ") {
                        stdout.extend_from_slice(&self.handle_v0_upload_pack(&request.stdin));
                    }
                }
            }
            "git-receive-pack" => {
                let caps = self.v0_receive_capabilities();
                stdout.extend_from_slice(&self.encode_v0_refs(&caps));
                if request.stdin != b"0000" && !request.stdin.is_empty() {
                    stdout.extend_from_slice(&self.handle_receive_pack(&request.stdin));
                }
            }
            other => {
                return SshExecResponse {
                    stdout: Vec::new(),
                    stderr: format!("unknown service {other}"),
                    exit_status: 127,
                };
            }
        }
        SshExecResponse {
            stdout,
            stderr: String::new(),
            exit_status: 0,
        }
    }
}

struct MockHost {
    workspace: String,
    docs: BTreeMap<String, DocumentInfo>,
    texts: BTreeMap<String, String>,
    folders: BTreeMap<String, FolderInfo>,
    folders_supported: bool,
    next_id: usize,
    data: BTreeMap<String, Value>,
    credentials: BTreeMap<String, String>,
    notifications: Vec<(String, String)>,
    now_time: Option<i64>,
    remote: InMemoryRemote,
    fail_documents_call: bool,
    fail_data_get_call: bool,
}

impl MockHost {
    fn new(workspace: &str) -> Self {
        Self {
            workspace: workspace.to_owned(),
            docs: BTreeMap::new(),
            texts: BTreeMap::new(),
            folders: BTreeMap::new(),
            folders_supported: true,
            next_id: 1,
            data: BTreeMap::new(),
            credentials: BTreeMap::new(),
            notifications: Vec::new(),
            now_time: Some(1_700_001_000),
            remote: InMemoryRemote::default(),
            fail_documents_call: false,
            fail_data_get_call: false,
        }
    }

    fn set_config(&mut self, cfg: Config) {
        let mut data = self.saved_data();
        data.config = Some(cfg);
        self.data
            .insert(self.workspace.clone(), serde_json::to_value(data).unwrap());
    }

    fn set_secret(&mut self, secret: &str) {
        self.credentials
            .insert(credential_name(&self.workspace), secret.to_owned());
    }

    fn saved_data(&self) -> Data {
        self.data
            .get(&self.workspace)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    fn add_folder(&mut self, parent: Option<&str>, title: &str) -> String {
        let id = format!("{}.f{}", self.workspace, self.next_id);
        self.next_id += 1;
        let path = match parent.and_then(|p| self.folders.get(p)) {
            Some(p) => format!("{}/{title}", p.path),
            None => title.to_owned(),
        };
        self.folders.insert(
            id.clone(),
            FolderInfo {
                workspace: self.workspace.clone(),
                folder: id.clone(),
                parent: parent.map(str::to_owned),
                path,
                title: title.to_owned(),
            },
        );
        id
    }

    fn add_doc(&mut self, parent: Option<&str>, title: &str, text: &str) -> String {
        self.add_doc_with_kind(parent, title, text, Some("markdown"))
    }

    fn add_doc_with_kind(
        &mut self,
        parent: Option<&str>,
        title: &str,
        text: &str,
        kind: Option<&str>,
    ) -> String {
        let id = format!("{}.d{}", self.workspace, self.next_id);
        self.next_id += 1;
        let path = match parent.and_then(|p| self.folders.get(p)) {
            Some(p) => format!("{}/{title}", p.path),
            None => title.to_owned(),
        };
        self.docs.insert(
            id.clone(),
            DocumentInfo {
                workspace: self.workspace.clone(),
                document: id.clone(),
                parent: parent.map(str::to_owned),
                path,
                title: title.to_owned(),
                kind: kind.map(str::to_owned),
            },
        );
        self.texts.insert(id.clone(), text.to_owned());
        id
    }

    fn update_doc_text(&mut self, doc_id: &str, new_text: &str) {
        self.texts.insert(doc_id.to_owned(), new_text.to_owned());
    }

    fn move_doc(&mut self, doc_id: &str, new_parent: Option<&str>, new_title: &str) {
        let path = match new_parent.and_then(|p| self.folders.get(p)) {
            Some(p) => format!("{}/{new_title}", p.path),
            None => new_title.to_owned(),
        };
        let doc = self.docs.get_mut(doc_id).expect("doc exists");
        doc.parent = new_parent.map(str::to_owned);
        doc.title = new_title.to_owned();
        doc.path = path;
    }

    fn delete_doc(&mut self, doc_id: &str) {
        self.docs.remove(doc_id);
        self.texts.remove(doc_id);
    }

    fn doc_by_path(&self, path: &str) -> Option<(&DocumentInfo, &str)> {
        self.docs
            .values()
            .find(|d| d.path == path)
            .map(|d| (d, self.texts[&d.document].as_str()))
    }
}

impl Host for MockHost {
    fn documents<'a>(
        &'a mut self,
        workspace: Option<&'a str>,
    ) -> HostFuture<'a, Vec<DocumentInfo>> {
        if self.fail_documents_call {
            return Box::pin(async { Err(GitError::Host("documents unavailable".into())) });
        }
        let docs: Vec<DocumentInfo> = self
            .docs
            .values()
            .filter(|d| workspace.is_none_or(|w| d.workspace == w))
            .cloned()
            .collect();
        Box::pin(async move { Ok(docs) })
    }

    fn document_text<'a>(&'a mut self, document: &'a str) -> HostFuture<'a, String> {
        let text = self.texts.get(document).cloned();
        Box::pin(async move {
            text.ok_or_else(|| GitError::Host(format!("missing document {document}")))
        })
    }

    fn folders<'a>(&'a mut self, workspace: &'a str) -> HostFuture<'a, Option<Vec<FolderInfo>>> {
        if !self.folders_supported {
            return Box::pin(async { Ok(None) });
        }
        let folders: Vec<FolderInfo> = self
            .folders
            .values()
            .filter(|f| f.workspace == workspace)
            .cloned()
            .collect();
        Box::pin(async move { Ok(Some(folders)) })
    }

    fn create_folder<'a>(
        &'a mut self,
        _workspace: &'a str,
        parent: Option<&'a str>,
        title: &'a str,
    ) -> HostFuture<'a, String> {
        let id = self.add_folder(parent, title);
        Box::pin(async move { Ok(id) })
    }

    fn create_document<'a>(
        &'a mut self,
        _workspace: &'a str,
        parent: Option<&'a str>,
        title: &'a str,
        text: &'a str,
    ) -> HostFuture<'a, String> {
        let id = self.add_doc(parent, title, text);
        Box::pin(async move { Ok(id) })
    }

    fn edit_document<'a>(
        &'a mut self,
        document: &'a str,
        start: usize,
        end: usize,
        insert: &'a str,
    ) -> HostFuture<'a, ()> {
        let result = match self.texts.get_mut(document) {
            Some(text) => {
                text.replace_range(start..end, insert);
                Ok(())
            }
            None => Err(GitError::Host(format!("missing document {document}"))),
        };
        Box::pin(async move { result })
    }

    fn data_get<'a>(&'a mut self, workspace: &'a str) -> HostFuture<'a, Value> {
        if self.fail_data_get_call {
            return Box::pin(async { Err(GitError::Host("data store unavailable".into())) });
        }
        let val = self.data.get(workspace).cloned().unwrap_or(Value::Null);
        Box::pin(async move { Ok(val) })
    }

    fn data_set<'a>(&'a mut self, workspace: &'a str, value: &'a Value) -> HostFuture<'a, ()> {
        self.data.insert(workspace.to_owned(), value.clone());
        Box::pin(async { Ok(()) })
    }

    fn fetch<'a>(&'a mut self, request: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
        let resp = self.remote.handle_http(request);
        Box::pin(async move { Ok(resp) })
    }

    fn ssh_exec<'a>(&'a mut self, request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        let resp = self.remote.handle_ssh(request);
        Box::pin(async move { Ok(resp) })
    }

    fn credential<'a>(&'a mut self, name: &'a str) -> HostFuture<'a, Option<String>> {
        let val = self.credentials.get(name).cloned();
        Box::pin(async move { Ok(val) })
    }

    fn set_credential<'a>(
        &'a mut self,
        name: &'a str,
        value: Option<&'a str>,
    ) -> HostFuture<'a, ()> {
        match value {
            Some(v) => {
                self.credentials.insert(name.to_owned(), v.to_owned());
            }
            None => {
                self.credentials.remove(name);
            }
        }
        Box::pin(async { Ok(()) })
    }

    fn notify<'a>(&'a mut self, title: &'a str, body: &'a str) -> HostFuture<'a, ()> {
        self.notifications.push((title.to_owned(), body.to_owned()));
        Box::pin(async { Ok(()) })
    }

    fn now(&mut self) -> Option<i64> {
        self.now_time
    }
}

fn default_https_config() -> Config {
    Config {
        url: "https://git.example.com/org/notes.git".into(),
        branch: "main".into(),
        ..Config::default()
    }
}

// ============================================================================
// Section A: error.rs & host.rs Coverage (Display, RPC JSON, Date BVA, Defaults)
// ============================================================================

#[test]
fn git_error_display_and_transport_code_mapping() {
    let cases: Vec<(GitError, &str)> = vec![
        (
            GitError::protocol("bad pkt"),
            "unexpected response from the Git server: bad pkt",
        ),
        (
            GitError::corrupt("bad zlib"),
            "malformed Git data: bad zlib",
        ),
        (
            GitError::remote("denied".into()),
            "the Git server reported: denied",
        ),
        (
            GitError::Http(502),
            "the Git server answered with HTTP status 502",
        ),
        (
            GitError::Unauthorized,
            "the Git server requires valid credentials",
        ),
        (
            GitError::UntrustedHostKey {
                algorithm: "ssh-ed25519".into(),
                fingerprint: "SHA256:abc".into(),
                well_known_host: Some("GitHub".into()),
            },
            "Verify SSH host key (ssh-ed25519, matches published GitHub key): SHA256:abc",
        ),
        (
            GitError::UntrustedHostKey {
                algorithm: "ssh-ed25519".into(),
                fingerprint: "SHA256:xyz".into(),
                well_known_host: None,
            },
            "Verify SSH host key (ssh-ed25519): SHA256:xyz",
        ),
        (
            GitError::HostKeyMismatch {
                expected: "SHA256:old".into(),
                actual: "SHA256:new".into(),
                algorithm: "ssh-ed25519".into(),
            },
            "SSH host key changed! Expected SHA256:old, got SHA256:new",
        ),
        (
            GitError::Unsupported("sha256".into()),
            "unsupported repository: sha256",
        ),
        (
            GitError::Rejected("non-ff".into()),
            "the Git server rejected the push: non-ff",
        ),
        (GitError::Host("disk full".into()), "disk full"),
        (
            GitError::NotConfigured,
            "Git synchronization is not configured for this workspace",
        ),
    ];

    for (err, expected) in cases {
        assert_eq!(err.to_string(), expected);
        let _: &dyn std::error::Error = &err;
    }

    assert_eq!(
        GitError::from_transport_code("auth_failed", "bad key"),
        GitError::Unauthorized
    );
    assert_eq!(
        GitError::from_transport_code(
            "untrusted_host_key",
            r#"{"algorithm":"ssh-ed25519","fingerprint":"SHA256:123","well_known_host":"GitLab"}"#
        ),
        GitError::UntrustedHostKey {
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:123".into(),
            well_known_host: Some("GitLab".into()),
        }
    );
    assert_eq!(
        GitError::from_transport_code("untrusted_host_key", "not-json"),
        GitError::Host("untrusted_host_key: not-json".into())
    );
    assert_eq!(
        GitError::from_transport_code(
            "host_key_mismatch",
            r#"{"expected":"SHA256:a","actual":"SHA256:b","algorithm":"ecdsa-sha2-nistp384"}"#
        ),
        GitError::HostKeyMismatch {
            expected: "SHA256:a".into(),
            actual: "SHA256:b".into(),
            algorithm: "ecdsa-sha2-nistp384".into(),
        }
    );
    assert_eq!(
        GitError::from_transport_code("host_key_mismatch", r#"{"expected":"only"}"#),
        GitError::Host(r#"host_key_mismatch: {"expected":"only"}"#.into())
    );
    assert_eq!(
        GitError::from_transport_code("tls_error", "expired cert"),
        GitError::Host("tls_error: expired cert".into())
    );
}

#[test]
fn host_rpc_json_round_trips_and_default_trait_methods() {
    let req = HttpRequest {
        url: "https://git.example.com/info/refs".into(),
        method: "POST",
        headers: vec![("Accept".into(), "application/octet-stream".into())],
        body: Some(b"hello".to_vec()),
    };
    let req_json = req.to_rpc_json();
    assert_eq!(req_json["url"], "https://git.example.com/info/refs");
    assert_eq!(req_json["method"], "POST");
    assert_eq!(req_json["headers"]["Accept"], "application/octet-stream");
    assert_eq!(req_json["body"], Base64::encode_string(b"hello"));

    // Object headers + valid base64 body
    let resp = HttpResponse::from_rpc_json(&json!({
        "status": 200,
        "headers": { "Content-Type": "text/plain" },
        "body": Base64::encode_string(b"ok")
    }))
    .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("content-type"), Some("text/plain"));
    assert_eq!(resp.header("x-missing"), None);
    assert_eq!(resp.body, b"ok");

    // Array headers + empty body
    let resp_arr = HttpResponse::from_rpc_json(&json!({
        "status": 204,
        "headers": [["X-Test", "42"]],
        "body": ""
    }))
    .unwrap();
    assert_eq!(resp_arr.header("x-test"), Some("42"));
    assert!(resp_arr.body.is_empty());

    // Invalid base64 body
    assert!(matches!(
        HttpResponse::from_rpc_json(&json!({ "status": 200, "body": "!!!not-b64!!!" })),
        Err(GitError::Host(_))
    ));

    // SshExecRequest & SshExecResponse
    let ssh_req = SshExecRequest {
        host: "github.com".into(),
        port: 22,
        username: "git".into(),
        private_key: "KEY".into(),
        expected_host_fingerprint: Some("SHA256:fp".into()),
        service: "git-upload-pack",
        repo_path: "org/repo.git".into(),
        protocol_v2: true,
        stdin: b"0000".to_vec(),
    };
    let ssh_json = ssh_req.to_rpc_json();
    assert_eq!(ssh_json["service"], "git-upload-pack");
    assert_eq!(ssh_json["stdin"], Base64::encode_string(b"0000"));

    let ssh_resp = SshExecResponse::from_rpc_json(&json!({
        "stdout": Base64::encode_string(b"pkt"),
        "stderr": "warn",
        "exit_status": 0
    }))
    .unwrap();
    assert_eq!(ssh_resp.stdout, b"pkt");
    assert_eq!(ssh_resp.stderr, "warn");
    assert_eq!(ssh_resp.exit_status, 0);

    let ssh_empty = SshExecResponse::from_rpc_json(&json!({ "exit_status": 1 })).unwrap();
    assert!(ssh_empty.stdout.is_empty());
    assert_eq!(ssh_empty.exit_status, 1);

    assert!(matches!(
        SshExecResponse::from_rpc_json(&json!({ "stdout": "***invalid***" })),
        Err(GitError::Host(_))
    ));

    // SshKeygenResult
    let kg_req = SshKeygenResult::request_json("ed25519", "user@refmd");
    assert_eq!(kg_req["algorithm"], "ed25519");
    assert_eq!(kg_req["comment"], "user@refmd");
    let kg = SshKeygenResult::from_rpc_json(&json!({
        "algorithm": "ed25519",
        "private_key": "PRIV",
        "public_key": "PUB",
        "fingerprint": "SHA256:abc"
    }));
    assert_eq!(kg.fingerprint, "SHA256:abc");

    // Default Host trait methods (`ssh_exec`, `ssh_keygen`, `time_offset_minutes`)
    struct MinimalHost;
    impl Host for MinimalHost {
        fn documents<'a>(&'a mut self, _: Option<&'a str>) -> HostFuture<'a, Vec<DocumentInfo>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn document_text<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, String> {
            Box::pin(async { Ok(String::new()) })
        }
        fn folders<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Option<Vec<FolderInfo>>> {
            Box::pin(async { Ok(None) })
        }
        fn create_folder<'a>(
            &'a mut self,
            _: &'a str,
            _: Option<&'a str>,
            _: &'a str,
        ) -> HostFuture<'a, String> {
            Box::pin(async { Ok(String::new()) })
        }
        fn create_document<'a>(
            &'a mut self,
            _: &'a str,
            _: Option<&'a str>,
            _: &'a str,
            _: &'a str,
        ) -> HostFuture<'a, String> {
            Box::pin(async { Ok(String::new()) })
        }
        fn edit_document<'a>(
            &'a mut self,
            _: &'a str,
            _: usize,
            _: usize,
            _: &'a str,
        ) -> HostFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn data_get<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Value> {
            Box::pin(async { Ok(Value::Null) })
        }
        fn data_set<'a>(&'a mut self, _: &'a str, _: &'a Value) -> HostFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn fetch<'a>(&'a mut self, _: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
            Box::pin(async { Err(GitError::Http(500)) })
        }
        fn credential<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Option<String>> {
            Box::pin(async { Ok(None) })
        }
        fn set_credential<'a>(&'a mut self, _: &'a str, _: Option<&'a str>) -> HostFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn notify<'a>(&'a mut self, _: &'a str, _: &'a str) -> HostFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn now(&mut self) -> Option<i64> {
            None
        }
    }

    let mut minimal = MinimalHost;
    assert_eq!(minimal.time_offset_minutes(), 0);
    assert!(matches!(
        block_on(minimal.ssh_exec(&ssh_req)),
        Err(GitError::Unsupported(_))
    ));
    assert!(matches!(
        block_on(minimal.ssh_keygen("ed25519", "test")),
        Err(GitError::Unsupported(_))
    ));
}

#[test]
fn parse_http_date_boundaries_and_invalid_inputs() {
    // Leap day 2024-02-29 00:00:00 GMT
    assert_eq!(
        parse_http_date("Thu, 29 Feb 2024 00:00:00 GMT"),
        Some(1_709_164_800)
    );
    // Century leap day 2000-02-29 12:30:45 GMT
    assert_eq!(
        parse_http_date("Tue, 29 Feb 2000 12:30:45 GMT"),
        Some(951_827_445)
    );
    // End of year / all months sanity
    assert_eq!(parse_http_date("Wed, 31 Dec 1969 23:59:59 GMT"), Some(-1));
    for (idx, month) in [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .enumerate()
    {
        let parsed = parse_http_date(&format!("Mon, 15 {month} 2025 00:00:00 GMT"));
        assert!(parsed.is_some(), "month {idx} ({month}) should parse");
    }

    // Rejected formats: non-GMT, RFC 850, ANSI asctime, malformed clock, bad month/day/year
    for bad in [
        "Sun, 06 Nov 1994 08:49:37 UTC",
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
        "Sun, 06 Foo 1994 08:49:37 GMT",
        "Sun, xx Nov 1994 08:49:37 GMT",
        "Sun, 06 Nov yyyy 08:49:37 GMT",
        "Sun, 06 Nov 1994 08:49 GMT",
        "Sun, 06 Nov 1994 08:xx:37 GMT",
        "",
    ] {
        assert_eq!(parse_http_date(bad), None, "expected None for {bad:?}");
    }
}

// ============================================================================
// Section B: protocol.rs Smart-HTTP (v2 & v0) & SSH Transport + Error BVA
// ============================================================================

#[test]
fn protocol_https_v2_and_v0_branch_fetch_push_and_auth() {
    for (proto, side_band, auth) in [
        (ProtocolVersion::V2, true, Auth::Bearer("pat-token".into())),
        (
            ProtocolVersion::V0,
            true,
            Auth::Basic {
                username: "ada".into(),
                password: "secret".into(),
            },
        ),
        (ProtocolVersion::V0, false, Auth::None),
    ] {
        let mut host = MockHost::new("ws");
        host.remote.protocol = proto;
        host.remote.side_band_64k = side_band;
        host.remote.required_auth = auth.clone();
        let c1 = host
            .remote
            .commit_text("main", &[("A.md", "one\n")], "first\n", 1_000);
        let c2 = host
            .remote
            .commit_text("main", &[("A.md", "two\n")], "second\n", 2_000);

        let mut remote = Remote::new("https://git.example.com/org/repo.git/", auth);
        let (tip, session) = block_on(remote.branch(&mut host, "main")).unwrap();
        assert_eq!(tip, Some(c2));
        assert_eq!(remote.server_time, Some(1_796_395_838));

        // Missing branch returns None
        let (missing, _) = block_on(remote.branch(&mut host, "does-not-exist")).unwrap();
        assert_eq!(missing, None);

        // Depth::One fetches only c2 (not parent c1)
        let store_one = block_on(remote.fetch(&mut host, &session, c2, Depth::One)).unwrap();
        assert!(store_one.contains_key(&c2));
        assert!(!store_one.contains_key(&c1));

        // Depth::Since(999) fetches both c2 and c1
        let store_since =
            block_on(remote.fetch(&mut host, &session, c2, Depth::Since(999))).unwrap();
        assert!(store_since.contains_key(&c2));
        assert!(store_since.contains_key(&c1));

        // Push a new commit c3 on top of c2
        let blob = Object::new(Kind::Blob, b"three\n".to_vec());
        let mut created = vec![blob.clone()];
        let files = BTreeMap::from([("A.md".into(), (MODE_FILE.into(), blob.id()))]);
        let tree_id = tree::write(&store_since, None, "", &files, &mut created).unwrap();
        let c3 = Object::new(
            Kind::Commit,
            object::encode_commit(
                tree_id,
                &[c2],
                &Signature {
                    name: "Test".into(),
                    email: "t@e.com".into(),
                    time: 3_000,
                },
                "third\n",
            ),
        );
        let c3_id = c3.id();
        created.push(c3);
        block_on(remote.push(&mut host, "main", c2, c3_id, &created)).unwrap();
        assert_eq!(host.remote.branch_tip("main"), Some(c3_id));
    }
}

#[test]
fn protocol_ssh_v2_and_v0_branch_fetch_push_and_errors() {
    for proto in [ProtocolVersion::V2, ProtocolVersion::V0] {
        let mut host = MockHost::new("ws");
        host.remote.protocol = proto;
        let c1 = host
            .remote
            .commit_text("main", &[("Note.md", "hello ssh\n")], "init\n", 1_000);

        let cfg = Config {
            url: "git@github.com:org/repo.git".into(),
            branch: "main".into(),
            host_key_fingerprint: Some("SHA256:pinned".into()),
            ..Config::default()
        }
        .validated()
        .unwrap();

        // Missing or blank private key -> Unauthorized
        let mut no_key = Remote::from_config(&cfg, Some("   ".into())).unwrap();
        assert_eq!(
            block_on(no_key.branch(&mut host, "main")).err(),
            Some(GitError::Unauthorized)
        );

        let mut remote = Remote::from_config(&cfg, Some("PRIVATE-KEY".into())).unwrap();
        let (tip, session) = block_on(remote.branch(&mut host, "main")).unwrap();
        assert_eq!(tip, Some(c1));

        let store = block_on(remote.fetch(&mut host, &session, c1, Depth::One)).unwrap();
        assert!(store.contains_key(&c1));

        // Push a new commit over SSH
        let blob = Object::new(Kind::Blob, b"updated ssh\n".to_vec());
        let mut created = vec![blob.clone()];
        let files = BTreeMap::from([("Note.md".into(), (MODE_FILE.into(), blob.id()))]);
        let tree_id = tree::write(&store, None, "", &files, &mut created).unwrap();
        let c2 = Object::new(
            Kind::Commit,
            object::encode_commit(
                tree_id,
                &[c1],
                &Signature {
                    name: "SSH".into(),
                    email: "ssh@example.com".into(),
                    time: 2_000,
                },
                "ssh push\n",
            ),
        );
        let c2_id = c2.id();
        created.push(c2);
        block_on(remote.push(&mut host, "main", c1, c2_id, &created)).unwrap();
        assert_eq!(host.remote.branch_tip("main"), Some(c2_id));
    }

    // SSH non-zero exit with stderr and without stderr
    let cfg = Config {
        url: "ssh://git@example.com:2222/org/repo.git".into(),
        branch: "main".into(),
        ..Config::default()
    }
    .validated()
    .unwrap();
    let mut host = MockHost::new("ws");
    host.remote.fault = RemoteFault::SshExitError {
        status: 128,
        stderr: "fatal: repository not found\n".into(),
    };
    let mut remote = Remote::from_config(&cfg, Some("KEY".into())).unwrap();
    assert_eq!(
        block_on(remote.branch(&mut host, "main")).err(),
        Some(GitError::Remote("fatal: repository not found".into()))
    );

    host.remote.fault = RemoteFault::SshExitError {
        status: 42,
        stderr: "   ".into(),
    };
    assert_eq!(
        block_on(remote.branch(&mut host, "main")).err(),
        Some(GitError::Remote(
            "git-upload-pack exited with status 42".into()
        ))
    );

    // Missing flush after SSH advertisement during fetch
    host.remote.fault = RemoteFault::None;
    let c1 = host
        .remote
        .commit_text("main", &[("A.md", "a\n")], "init\n", 10);
    let (_, session) = block_on(remote.branch(&mut host, "main")).unwrap();
    host.remote.fault = RemoteFault::MissingSshAdvFlush;
    assert!(matches!(
        block_on(remote.fetch(&mut host, &session, c1, Depth::One)),
        Err(GitError::Protocol(_))
    ));
}

#[test]
fn protocol_error_bva_http_statuses_framing_and_corrupt_pack() {
    // Invalid config URL -> Remote::from_config error
    let bad_cfg = Config {
        url: "ftp://invalid".into(),
        branch: "main".into(),
        ..Config::default()
    };
    assert!(matches!(
        Remote::from_config(&bad_cfg, None),
        Err(GitError::Host(_))
    ));

    let make_remote = || Remote::new("https://git.example.com/org/repo.git", Auth::None);

    // HTTP 401, 403, 404, 500
    for (status, expected) in [
        (401, GitError::Unauthorized),
        (403, GitError::Unauthorized),
        (404, GitError::Http(404)),
        (500, GitError::Http(500)),
    ] {
        let mut host = MockHost::new("ws");
        host.remote.fault = RemoteFault::HttpStatus(status);
        let mut remote = make_remote();
        assert_eq!(
            block_on(remote.branch(&mut host, "main")).err(),
            Some(expected)
        );
    }

    // Non-smart-HTTP Content-Type, missing service flush, unexpected advertisement packet, unexpected ls-refs delimiter
    for fault in [
        RemoteFault::BadContentType,
        RemoteFault::MissingServiceFlush,
        RemoteFault::UnexpectedAdvPacket,
        RemoteFault::UnexpectedLsRefsDelimiter,
    ] {
        let mut host = MockHost::new("ws");
        host.remote.fault = fault;
        let mut remote = make_remote();
        assert!(matches!(
            block_on(remote.branch(&mut host, "main")),
            Err(GitError::Protocol(_))
        ));
    }

    // SHA-256 object-format -> Unsupported
    {
        let mut host = MockHost::new("ws");
        host.remote.object_format = "sha256".into();
        let mut remote = make_remote();
        assert!(matches!(
            block_on(remote.branch(&mut host, "main")),
            Err(GitError::Unsupported(_))
        ));
    }

    // Fetch faults across both v2 and v0: ERR line, missing packfile, corrupt packfile
    for proto in [ProtocolVersion::V2, ProtocolVersion::V0] {
        let mut host = MockHost::new("ws");
        host.remote.protocol = proto;
        let c1 = host
            .remote
            .commit_text("main", &[("A.md", "a\n")], "init\n", 10);
        let mut remote = make_remote();
        let (_, session) = block_on(remote.branch(&mut host, "main")).unwrap();

        host.remote.fault = RemoteFault::ErrOnFetch("forbidden want".into());
        assert_eq!(
            block_on(remote.fetch(&mut host, &session, c1, Depth::One)).err(),
            Some(GitError::Remote("forbidden want".into()))
        );

        host.remote.fault = RemoteFault::MissingPackfile;
        assert!(matches!(
            block_on(remote.fetch(&mut host, &session, c1, Depth::One)),
            Err(GitError::Protocol(_))
        ));

        host.remote.fault = RemoteFault::CorruptPackfile;
        assert!(matches!(
            block_on(remote.fetch(&mut host, &session, c1, Depth::One)),
            Err(GitError::Corrupt(_))
        ));
    }

    // Push faults: missing report-status, ref moved before push, ng ref, unpack failure, incomplete report
    {
        let mut host = MockHost::new("ws");
        let c1 = host
            .remote
            .commit_text("main", &[("A.md", "a\n")], "init\n", 10);
        let mut remote = make_remote();

        // Wrong `old` oid -> Rejected before even posting pack
        assert!(matches!(
            block_on(remote.push(&mut host, "main", ObjectId::ZERO, c1, &[])),
            Err(GitError::Rejected(_))
        ));

        // Server lacks report-status capability
        host.remote.report_status = false;
        assert!(matches!(
            block_on(remote.push(&mut host, "main", c1, c1, &[])),
            Err(GitError::Protocol(_))
        ));
        host.remote.report_status = true;

        host.remote.fault = RemoteFault::NgPushRef("non-fast-forward".into());
        assert_eq!(
            block_on(remote.push(&mut host, "main", c1, c1, &[])),
            Err(GitError::Rejected("non-fast-forward".into()))
        );

        host.remote.fault = RemoteFault::UnpackFail("bad object".into());
        assert_eq!(
            block_on(remote.push(&mut host, "main", c1, c1, &[])),
            Err(GitError::Rejected("bad object".into()))
        );

        host.remote.fault = RemoteFault::IncompletePushReport;
        assert!(matches!(
            block_on(remote.push(&mut host, "main", c1, c1, &[])),
            Err(GitError::Protocol(_))
        ));
    }
}

// ============================================================================
// Section C: sync.rs Full State-Transition Matrix & Conflict/Merge/Scope BVA
// ============================================================================

#[test]
fn sync_bootstrap_clone_populated_remote_with_nested_folders_and_non_markdown_files() {
    let mut host = MockHost::new("ws");
    host.set_config(default_https_config());
    host.remote.commit_bytes(
        "main",
        &[
            ("README.md", b"# Root Note\n"),
            ("Notes/Deep/Guide.md", b"Nested guide\n"),
            (".gitignore", b"*.tmp\n"),
            ("corrupt-non-utf8.md", &[0xFF, 0xFE, 0x80]),
            ("assets/logo.png", &[0x89, 0x50, 0x4E, 0x47, 0x00, 0xFF]),
        ],
        "Initial populated repo\n",
        1_700_000_000,
    );

    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert_eq!(outcome.created, 2);
    assert_eq!(outcome.updated, 0);
    assert_eq!(outcome.exported, 0);
    assert!(outcome.pushed.is_none());
    assert_eq!(outcome.summary(), "2 documents updated from Git.");

    // Nested folders were created and documents placed inside them.
    assert_eq!(host.doc_by_path("README").unwrap().1, "# Root Note\n");
    assert_eq!(
        host.doc_by_path("Notes/Deep/Guide").unwrap().1,
        "Nested guide\n"
    );
    // `.gitignore`, binary asset, and non-UTF-8 `.md` were NOT imported as RefMD notes.
    assert_eq!(host.docs.len(), 2);

    // Also verify client without folder support (`folders() -> Ok(None)`):
    let mut flat_host = MockHost::new("ws");
    flat_host.folders_supported = false;
    flat_host.set_config(default_https_config());
    flat_host.remote.commit_text(
        "main",
        &[("Dir/Sub/Flat.md", "flat content\n")],
        "init\n",
        1_700_000_000,
    );
    let flat_out = block_on(synchronize(&mut flat_host, &Settings::default(), "ws")).unwrap();
    assert_eq!(flat_out.created, 1);
    assert_eq!(flat_host.doc_by_path("Flat").unwrap().1, "flat content\n");
}

#[test]
fn sync_initial_push_to_empty_remote_and_noop_when_up_to_date() {
    let mut host = MockHost::new("ws");
    host.set_config(default_https_config());
    let f_id = host.add_folder(None, "Projects");
    host.add_doc(None, "Home", "# Home\n");
    host.add_doc(Some(&f_id), "Roadmap", "- Ship\n");
    // Non-markdown plugin document must be ignored.
    host.add_doc_with_kind(None, "Board", "{}", Some("org.refmd.canvas/canvas"));

    let settings = Settings {
        author_name: Some("Alice".into()),
        author_email: Some("alice@example.com".into()),
        workspaces: BTreeMap::new(),
    };
    let opts = SyncOptions {
        mode: SyncMode::Both,
        commit_message: Some("  Initial workspace export  ".into()),
    };
    let outcome = block_on(synchronize_with(&mut host, &settings, "ws", opts)).unwrap();
    assert_eq!(outcome.exported, 2);
    assert!(outcome.pushed.is_some());
    assert_eq!(outcome.summary(), "2 files committed and pushed.");

    let remote_files = host.remote.text_files_at("main", "");
    assert_eq!(
        remote_files,
        BTreeMap::from([
            ("Home.md".into(), "# Home\n".into()),
            ("Projects/Roadmap.md".into(), "- Ship\n".into()),
        ])
    );
    let data = host.saved_data();
    assert_eq!(data.state.history.len(), 1);
    assert_eq!(data.state.history[0].subject, "Initial workspace export");
    assert_eq!(data.state.history[0].author, "Alice");

    // Second sync with no local or remote changes is a fast no-op.
    let fetches_before = host.remote.fetch_count;
    let noop = block_on(synchronize(&mut host, &settings, "ws")).unwrap();
    assert_eq!(noop, Outcome::default());
    assert_eq!(noop.summary(), "Already up to date.");
    assert_eq!(host.remote.fetch_count, fetches_before);
}

#[test]
fn sync_fast_forward_pull_modify_move_and_delete() {
    let mut host = MockHost::new("ws");
    host.set_config(default_https_config());
    host.remote.commit_text(
        "main",
        &[
            ("Keep.md", "v1\n"),
            ("MoveMe.md", "same body\n"),
            ("DeleteMe.md", "bye\n"),
        ],
        "v1\n",
        1_000,
    );
    block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();

    // Remote modifies Keep.md, moves MoveMe.md -> Archive/Moved.md (same content),
    // deletes DeleteMe.md, and adds BrandNew.md.
    host.remote.commit_text(
        "main",
        &[
            ("Keep.md", "v2 from git\n"),
            ("Archive/Moved.md", "same body\n"),
            ("BrandNew.md", "fresh\n"),
        ],
        "remote delta\n",
        2_000,
    );

    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert_eq!(outcome.updated, 1);
    assert_eq!(outcome.created, 1);
    assert_eq!(outcome.removed, vec!["DeleteMe".to_owned()]);
    assert!(outcome.pushed.is_none());
    assert_eq!(
        outcome.summary(),
        "2 documents updated from Git, 1 documents no longer in Git."
    );
    assert_eq!(host.doc_by_path("Keep").unwrap().1, "v2 from git\n");
    assert_eq!(host.doc_by_path("BrandNew").unwrap().1, "fresh\n");
    assert!(
        host.notifications
            .iter()
            .any(|(title, _)| title == "Documents removed from Git")
    );
    // Deleted doc is recorded in `state.excluded` so it isn't re-exported.
    let deleted_id = host.doc_by_path("DeleteMe").unwrap().0.document.clone();
    assert!(host.saved_data().state.excluded.contains(&deleted_id));
}

#[test]
fn sync_fast_forward_push_create_edit_move_delete_and_preserves_binary() {
    let mut host = MockHost::new("ws");
    host.set_config(default_https_config());
    host.remote.commit_bytes(
        "main",
        &[
            ("EditMe.md", b"before\n"),
            ("MoveMe.md", b"movable\n"),
            ("DropMe.md", b"drop\n"),
            ("assets/icon.bin", &[1, 2, 3, 4]),
        ],
        "seed\n",
        1_000,
    );
    block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();

    let edit_id = host.doc_by_path("EditMe").unwrap().0.document.clone();
    let move_id = host.doc_by_path("MoveMe").unwrap().0.document.clone();
    let drop_id = host.doc_by_path("DropMe").unwrap().0.document.clone();

    host.update_doc_text(&edit_id, "after\n");
    let folder = host.add_folder(None, "Sorted");
    host.move_doc(&move_id, Some(&folder), "Renamed");
    host.delete_doc(&drop_id);
    host.add_doc(None, "Added", "new note\n");

    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert!(outcome.pushed.is_some());
    assert_eq!(outcome.exported, 3);

    let files = host.remote.files_at("main", "");
    assert_eq!(
        files.get("EditMe.md").map(Vec::as_slice),
        Some(&b"after\n"[..])
    );
    assert_eq!(
        files.get("Sorted/Renamed.md").map(Vec::as_slice),
        Some(&b"movable\n"[..])
    );
    assert_eq!(
        files.get("Added.md").map(Vec::as_slice),
        Some(&b"new note\n"[..])
    );
    assert!(!files.contains_key("MoveMe.md"));
    assert!(!files.contains_key("DropMe.md"));
    // Non-Markdown binary file in remote tree is preserved verbatim!
    assert_eq!(
        files.get("assets/icon.bin").map(Vec::as_slice),
        Some(&[1, 2, 3, 4][..])
    );
}

#[test]
fn sync_modes_pull_only_push_only_subfolder_and_config_resolution() {
    // Missing config -> NotConfigured
    let mut unconfigured = MockHost::new("ws");
    assert_eq!(
        block_on(resolve_config(
            &mut unconfigured,
            &Settings::default(),
            "ws"
        ))
        .err(),
        Some(GitError::NotConfigured)
    );
    // Invalid config -> NotConfigured
    let mut invalid_settings = Settings::default();
    invalid_settings.workspaces.insert(
        "ws".into(),
        Config {
            url: "http://insecure.example.com/repo.git".into(),
            branch: "main".into(),
            ..Config::default()
        },
    );
    assert_eq!(
        block_on(resolve_config(&mut unconfigured, &invalid_settings, "ws")).err(),
        Some(GitError::NotConfigured)
    );

    // Config fallback via Settings.workspaces + subfolder scoping (`folder = "notes"`)
    let mut host = MockHost::new("ws");
    let mut settings = Settings::default();
    settings.workspaces.insert(
        "ws".into(),
        Config {
            url: "https://git.example.com/org/repo.git".into(),
            branch: "main".into(),
            folder: "notes".into(),
            ..Config::default()
        },
    );
    host.remote.commit_text(
        "main",
        &[
            ("README.md", "repo root readme\n"),
            ("notes/Doc.md", "initial\n"),
        ],
        "seed\n",
        1_000,
    );

    // PullOnly imports `notes/Doc.md` without touching `README.md`
    let pull1 = block_on(synchronize_with(
        &mut host,
        &settings,
        "ws",
        SyncOptions {
            mode: SyncMode::PullOnly,
            commit_message: None,
        },
    ))
    .unwrap();
    assert_eq!(pull1.created, 1);
    assert!(pull1.pushed.is_none());
    assert_eq!(host.docs.len(), 1);

    // Local edit + PullOnly when remote did NOT move -> immediate no-op
    let doc_id = host.doc_by_path("Doc").unwrap().0.document.clone();
    host.update_doc_text(&doc_id, "local draft\n");
    let pull_noop = block_on(synchronize_with(
        &mut host,
        &settings,
        "ws",
        SyncOptions {
            mode: SyncMode::PullOnly,
            commit_message: None,
        },
    ))
    .unwrap();
    assert_eq!(pull_noop, Outcome::default());

    // Remote adds `notes/Extra.md`; PullOnly pulls it without pushing `Doc.md`,
    // and keeps `Doc.md` pending in `inspect_workspace`.
    host.remote.commit_text(
        "main",
        &[
            ("README.md", "repo root readme\n"),
            ("notes/Doc.md", "initial\n"),
            ("notes/Extra.md", "from git\n"),
        ],
        "add extra\n",
        2_000,
    );
    let pull2 = block_on(synchronize_with(
        &mut host,
        &settings,
        "ws",
        SyncOptions {
            mode: SyncMode::PullOnly,
            commit_message: None,
        },
    ))
    .unwrap();
    assert_eq!(pull2.created, 1);
    assert!(pull2.pushed.is_none());
    let saved = host.saved_data();
    let inspection = block_on(inspect_workspace(
        &mut host,
        settings.workspaces.get("ws"),
        &saved.state,
        "ws",
    ));
    assert_eq!(inspection.changes.len(), 1);
    assert_eq!(inspection.changes[0].kind, "M");
    assert_eq!(inspection.changes[0].path, "Doc.md");

    // PushOnly pushes `Doc.md` and preserves `README.md` outside `notes/`
    let push = block_on(synchronize_with(
        &mut host,
        &settings,
        "ws",
        SyncOptions {
            mode: SyncMode::PushOnly,
            commit_message: Some("push draft".into()),
        },
    ))
    .unwrap();
    assert_eq!(push.exported, 1);
    assert!(push.pushed.is_some());
    let all_remote = host.remote.text_files_at("main", "");
    assert_eq!(all_remote["README.md"], "repo root readme\n");
    assert_eq!(all_remote["notes/Doc.md"], "local draft\n");
    assert_eq!(all_remote["notes/Extra.md"], "from git\n");
}

#[test]
fn sync_diverged_non_overlapping_same_file_and_different_files_auto_merge() {
    let mut host = MockHost::new("ws");
    host.set_config(default_https_config());
    host.remote.commit_text(
        "main",
        &[
            ("Shared.md", "line1\nline2\nline3\nline4\nline5\n"),
            ("Left.md", "left base\n"),
            ("Right.md", "right base\n"),
        ],
        "base\n",
        1_000,
    );
    block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();

    // Local edits top of Shared.md and Left.md
    let shared_id = host.doc_by_path("Shared").unwrap().0.document.clone();
    let left_id = host.doc_by_path("Left").unwrap().0.document.clone();
    host.update_doc_text(&shared_id, "LINE1-LOCAL\nline2\nline3\nline4\nline5\n");
    host.update_doc_text(&left_id, "left local\n");

    // Remote edits bottom of Shared.md and Right.md.
    // Force `state.time` forward so `Depth::Since` omits the base commit,
    // exercising `BaseTexts` secondary `remote.fetch(base, Depth::One)`!
    let mut data = host.saved_data();
    data.state.time = 5_000;
    host.data
        .insert("ws".into(), serde_json::to_value(data).unwrap());

    host.remote.commit_text(
        "main",
        &[
            ("Shared.md", "line1\nline2\nline3\nline4\nLINE5-REMOTE\n"),
            ("Left.md", "left base\n"),
            ("Right.md", "right remote\n"),
        ],
        "remote edit\n",
        6_000,
    );

    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert!(outcome.conflicts.is_empty());
    assert!(!outcome.push_held_for_conflicts);
    assert!(outcome.pushed.is_some());
    assert_eq!(
        host.doc_by_path("Shared").unwrap().1,
        "LINE1-LOCAL\nline2\nline3\nline4\nLINE5-REMOTE\n"
    );
    assert_eq!(host.doc_by_path("Left").unwrap().1, "left local\n");
    assert_eq!(host.doc_by_path("Right").unwrap().1, "right remote\n");

    let remote_files = host.remote.text_files_at("main", "");
    assert_eq!(
        remote_files["Shared.md"],
        "LINE1-LOCAL\nline2\nline3\nline4\nLINE5-REMOTE\n"
    );
    assert_eq!(remote_files["Left.md"], "left local\n");
    assert_eq!(remote_files["Right.md"], "right remote\n");
}

#[test]
fn sync_diverged_overlapping_conflict_pause_resolve_and_push() {
    let mut host = MockHost::new("ws");
    host.set_config(default_https_config());
    host.remote
        .commit_text("main", &[("Doc.md", "base line\n")], "base\n", 1_000);
    block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();

    let doc_id = host.doc_by_path("Doc").unwrap().0.document.clone();
    host.update_doc_text(&doc_id, "local version\n");
    host.remote
        .commit_text("main", &[("Doc.md", "remote version\n")], "remote\n", 2_000);

    // Sync detects overlapping conflict, writes markers, notifies, and holds push!
    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert_eq!(outcome.conflicts, vec!["Doc".to_owned()]);
    assert!(outcome.push_held_for_conflicts);
    assert!(outcome.pushed.is_none());
    assert!(
        outcome
            .summary()
            .contains("1 conflicts to resolve (push paused)")
    );
    assert!(host.notifications.iter().any(|(t, _)| t == "Git conflicts"));

    let conflicted_text = host.doc_by_path("Doc").unwrap().1.to_owned();
    assert!(has_conflict_markers(&conflicted_text));
    assert!(conflicted_text.contains("local version"));
    assert!(conflicted_text.contains("remote version"));

    // Inspecting workspace reports the unresolved conflict.
    let saved = host.saved_data();
    let inspection = block_on(inspect_workspace(
        &mut host,
        saved.config.as_ref(),
        &saved.state,
        "ws",
    ));
    assert_eq!(inspection.conflicts.len(), 1);
    assert_eq!(inspection.conflicts[0].document, doc_id);

    // Re-syncing while conflict markers remain still holds push!
    let still_held = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert!(still_held.push_held_for_conflicts);
    assert!(still_held.pushed.is_none());
    assert_eq!(
        still_held.summary(),
        "push paused until conflicts are resolved."
    );

    // Resolve by keeping Ours (RefMD), then re-resolve on clean doc returns Ok(false).
    assert!(
        block_on(resolve_document_conflict(
            &mut host,
            &doc_id,
            ConflictSide::Ours
        ))
        .unwrap()
    );
    assert!(
        !block_on(resolve_document_conflict(
            &mut host,
            &doc_id,
            ConflictSide::Theirs
        ))
        .unwrap()
    );
    assert_eq!(host.doc_by_path("Doc").unwrap().1, "local version\n");

    // Now sync commits and pushes cleanly!
    let final_out = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert!(final_out.conflicts.is_empty());
    assert!(!final_out.push_held_for_conflicts);
    assert!(final_out.pushed.is_some());
    assert_eq!(
        host.remote.text_files_at("main", "")["Doc.md"],
        "local version\n"
    );
}

#[test]
fn sync_diverged_modify_vs_delete_and_add_vs_add_boundaries() {
    let mut host = MockHost::new("ws");
    host.set_config(default_https_config());
    host.remote.commit_text(
        "main",
        &[
            ("ModLocalDelRemote.md", "base1\n"),
            ("DelLocalModRemote.md", "base2\n"),
            ("DelBoth.md", "base3\n"),
            ("SameEdit.md", "base4\n"),
        ],
        "base\n",
        1_000,
    );
    block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();

    let mod_local_id = host
        .doc_by_path("ModLocalDelRemote")
        .unwrap()
        .0
        .document
        .clone();
    let del_local_id = host
        .doc_by_path("DelLocalModRemote")
        .unwrap()
        .0
        .document
        .clone();
    let del_both_id = host.doc_by_path("DelBoth").unwrap().0.document.clone();
    let same_edit_id = host.doc_by_path("SameEdit").unwrap().0.document.clone();

    host.update_doc_text(&mod_local_id, "local edit survives\n");
    host.delete_doc(&del_local_id);
    host.delete_doc(&del_both_id);
    host.update_doc_text(&same_edit_id, "identical edit\n");

    // Add-vs-add: identical content and differing content
    host.add_doc(None, "AddSame", "same new content\n");
    host.add_doc(None, "AddDiff", "local new content\n");

    host.remote.commit_text(
        "main",
        &[
            ("DelLocalModRemote.md", "remote edit survives\n"),
            ("SameEdit.md", "identical edit\n"),
            ("AddSame.md", "same new content\n"),
            ("AddDiff.md", "remote new content\n"),
        ],
        "diverged\n",
        2_000,
    );

    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert!(outcome.conflicts.is_empty());
    assert!(outcome.pushed.is_some());

    let remote_files = host.remote.text_files_at("main", "");
    // Local modification survived remote deletion
    assert_eq!(
        remote_files["ModLocalDelRemote.md"],
        "local edit survives\n"
    );
    // Remote modification survived local deletion and was re-created locally
    assert_eq!(
        remote_files["DelLocalModRemote.md"],
        "remote edit survives\n"
    );
    assert_eq!(
        host.doc_by_path("DelLocalModRemote").unwrap().1,
        "remote edit survives\n"
    );
    // Deleted on both sides -> absent from remote and state
    assert!(!remote_files.contains_key("DelBoth.md"));
    // Identical concurrent edit -> clean, no conflict
    assert_eq!(remote_files["SameEdit.md"], "identical edit\n");
    // Add-vs-add identical content -> single file bound cleanly
    assert_eq!(remote_files["AddSame.md"], "same new content\n");
    // Add-vs-add differing content -> remote kept at AddDiff.md, local exported at AddDiff (2).md
    assert_eq!(remote_files["AddDiff.md"], "remote new content\n");
    assert_eq!(remote_files["AddDiff (2).md"], "local new content\n");
}

#[test]
fn sync_retries_on_concurrent_push_rejection_and_fails_after_max_attempts() {
    let mut host = MockHost::new("ws");
    host.set_config(default_https_config());
    host.remote
        .commit_text("main", &[("A.md", "base\n")], "base\n", 1_000);
    block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();

    let a_id = host.doc_by_path("A").unwrap().0.document.clone();
    host.update_doc_text(&a_id, "local change\n");

    // 1 concurrent remote commit during push -> attempt 1 rejected, attempt 2 merges & succeeds!
    host.remote.race_commits_remaining = 1;
    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert!(outcome.pushed.is_some());
    assert_eq!(outcome.created, 1); // imported Race-0.md from the racing commit
    assert_eq!(
        host.remote.text_files_at("main", "")["A.md"],
        "local change\n"
    );
    assert!(
        host.remote
            .text_files_at("main", "")
            .contains_key("Race-0.md")
    );

    // 3 consecutive rejections -> exhausts retry budget (attempts < 3) and returns Rejected!
    host.update_doc_text(&a_id, "another local change\n");
    host.remote.fault = RemoteFault::NgPushRef("locked".into());
    assert_eq!(
        block_on(synchronize(&mut host, &Settings::default(), "ws")),
        Err(GitError::Rejected("locked".into()))
    );
}

#[test]
fn sync_selective_scope_preserves_unselected_remote_and_local_files() {
    let mut host = MockHost::new("ws");
    let f_sync = host.add_folder(None, "Synced");
    let d_in_folder = host.add_doc(Some(&f_sync), "Note1", "one\n");
    let d_explicit = host.add_doc(None, "Explicit", "two\n");
    let d_unselected = host.add_doc(None, "Private", "secret\n");

    host.remote.commit_text(
        "main",
        &[
            ("README.md", "keep me in git\n"),
            ("Synced/FromGit.md", "remote in folder\n"),
        ],
        "seed\n",
        1_000,
    );

    host.set_config(Config {
        url: "https://git.example.com/org/notes.git".into(),
        branch: "main".into(),
        included_documents: Some(BTreeSet::from([d_explicit.clone()])),
        included_folders: BTreeSet::from([f_sync.clone()]),
        ..Config::default()
    });

    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert_eq!(outcome.created, 1); // Synced/FromGit.md imported
    assert!(outcome.pushed.is_some());

    let remote_files = host.remote.text_files_at("main", "");
    assert_eq!(remote_files["README.md"], "keep me in git\n");
    assert_eq!(remote_files["Synced/Note1.md"], "one\n");
    assert_eq!(remote_files["Synced/FromGit.md"], "remote in folder\n");
    assert_eq!(remote_files["Explicit.md"], "two\n");
    assert!(!remote_files.contains_key("Private.md"));
    assert!(host.doc_by_path("README").is_none());
    let _ = (d_in_folder, d_unselected);

    // Now uncheck `d_explicit`: it must remain in Git (preserved_remote) and in `state.files` (retained_state)!
    host.set_config(Config {
        url: "https://git.example.com/org/notes.git".into(),
        branch: "main".into(),
        included_documents: Some(BTreeSet::new()),
        included_folders: BTreeSet::from([f_sync]),
        ..Config::default()
    });
    host.add_doc(
        Some(&host.folders.keys().next().unwrap().clone()),
        "Note2",
        "three\n",
    );
    let out2 = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert!(out2.pushed.is_some());
    let remote_after = host.remote.text_files_at("main", "");
    assert_eq!(remote_after["Explicit.md"], "two\n");
    assert_eq!(remote_after["Synced/Note2.md"], "three\n");
    assert!(host.saved_data().state.files.contains_key("Explicit.md"));
}

#[test]
fn sync_over_ssh_end_to_end_and_history_truncation() {
    let mut host = MockHost::new("ws");
    host.set_config(Config {
        url: "git@github.com:org/notes.git".into(),
        branch: "main".into(),
        host_key_fingerprint: Some("SHA256:pinned".into()),
        ..Config::default()
    });
    host.set_secret("OPENSSH-PRIVATE-KEY");

    // Seed 16 commits on remote (including one with empty message -> "(no message)")
    // to exercise `collect_commit_history` and `MAX_HISTORY_ENTRIES` (15) capping.
    for i in 0..16 {
        let msg = if i == 15 { "" } else { "commit\n" };
        host.remote.commit_text(
            "main",
            &[("Log.md", &format!("step {i}\n"))],
            msg,
            1_700_000_000 + i * 10,
        );
    }

    let pull = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert_eq!(pull.created, 1);
    assert_eq!(host.doc_by_path("Log").unwrap().1, "step 15\n");
    assert_eq!(host.saved_data().state.history[0].subject, "(no message)");

    let log_id = host.doc_by_path("Log").unwrap().0.document.clone();
    host.update_doc_text(&log_id, "step 16 via ssh\n");
    let push = block_on(synchronize(&mut host, &Settings::default(), "ws")).unwrap();
    assert!(push.pushed.is_some());
    assert_eq!(
        host.remote.text_files_at("main", "")["Log.md"],
        "step 16 via ssh\n"
    );
    assert!(host.saved_data().state.history.len() <= 15);
    assert!(
        host.remote
            .ssh_requests
            .iter()
            .any(|(s, _)| *s == "git-upload-pack")
    );
    assert!(
        host.remote
            .ssh_requests
            .iter()
            .any(|(s, _)| *s == "git-receive-pack")
    );
}

#[test]
fn sync_inspect_workspace_matrix() {
    let mut host = MockHost::new("ws");
    let d_mod = host.add_doc(None, "Mod", "new text\n");
    let d_moved = host.add_doc(None, "Moved", "same\n");
    let d_added = host.add_doc(None, "Added", "added\n");
    let d_excluded = host.add_doc(None, "Excluded", "ignored\n");
    let d_conflict = host.add_doc(
        None,
        "UntrackedConflict",
        "<<<<<<< RefMD\na\n=======\nb\n>>>>>>> Git\n",
    );
    host.add_doc_with_kind(None, "Canvas", "{}", Some("org.refmd.canvas/canvas"));

    let mut state = State::default();
    state.files.insert(
        "Mod.md".into(),
        FileState {
            blob: object::hash(Kind::Blob, b"old text\n").to_hex(),
            document: d_mod,
            location: "Mod".into(),
        },
    );
    state.files.insert(
        "OldName.md".into(),
        FileState {
            blob: object::hash(Kind::Blob, b"same\n").to_hex(),
            document: d_moved,
            location: "OldName".into(),
        },
    );
    state.files.insert(
        "Deleted.md".into(),
        FileState {
            blob: object::hash(Kind::Blob, b"gone\n").to_hex(),
            document: "ws.deleted".into(),
            location: "Deleted".into(),
        },
    );
    state.excluded.insert(d_excluded);

    let inspection = block_on(inspect_workspace(&mut host, None, &state, "ws"));
    assert_eq!(inspection.tracked_count, 3);
    assert_eq!(inspection.conflicts.len(), 1);
    assert_eq!(inspection.conflicts[0].document, d_conflict);
    assert_eq!(inspection.conflicts[0].path, "UntrackedConflict.md");

    let summary: Vec<(&str, &str)> = inspection
        .changes
        .iter()
        .map(|c| (c.kind, c.path.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("A", "Added.md"),
            ("D", "Deleted.md"),
            ("M", "Mod.md"),
            ("M", "OldName.md"),
            ("A", "UntrackedConflict.md"),
        ]
    );
    let _ = d_added;

    // Host failure on `documents()` returns empty default inspection cleanly.
    host.fail_documents_call = true;
    let failed = block_on(inspect_workspace(&mut host, None, &state, "ws"));
    assert_eq!(failed.tracked_count, 0);
    assert!(failed.changes.is_empty());
}

#[test]
fn sync_fails_with_corrupt_when_remote_tree_references_missing_blob() {
    let mut host = MockHost::new("ws");
    host.set_config(Config {
        url: "https://example.test/org/repo.git".into(),
        branch: "main".into(),
        ..Config::default()
    });
    host.remote.commit_text(
        "main",
        &[("Missing.md", "missing body\n")],
        "add missing blob doc",
        1_700_000_100,
    );
    let missing_blob = object::hash(Kind::Blob, b"missing body\n");
    host.remote.store.remove(&missing_blob);

    let err = block_on(synchronize(&mut host, &Settings::default(), "ws"))
        .expect_err("missing blob referenced by remote tree must fail sync with Corrupt");
    assert!(
        matches!(&err, GitError::Corrupt(msg) if msg.contains("missing")),
        "expected Corrupt missing blob error, got: {err:?}"
    );
}

#[test]
fn sync_preserves_present_non_utf8_markdown_blob() {
    let mut host = MockHost::new("ws");
    host.set_config(Config {
        url: "https://example.test/org/repo.git".into(),
        branch: "main".into(),
        ..Config::default()
    });
    host.remote.commit_bytes(
        "main",
        &[("Good.md", b"hello\n"), ("Binary.md", b"\xff\xfe\xfd")],
        "add utf8 and binary md",
        1_700_000_100,
    );

    let outcome = block_on(synchronize(&mut host, &Settings::default(), "ws"))
        .expect("present non-UTF-8 blob should be preserved rather than failing sync");
    assert_eq!(outcome.created, 1);
    assert!(host.doc_by_path("Good").is_some());
    assert!(host.doc_by_path("Binary").is_none());
}

#[test]
fn inspect_workspace_does_not_report_false_deletion_on_document_text_error_and_config_rejects_corrupt_state()
 {
    let mut host = MockHost::new("ws");
    let doc_id = host.add_doc(None, "Tracked", "body\n");
    let mut state = State::default();
    state.files.insert(
        "Tracked.md".into(),
        FileState {
            blob: object::hash(Kind::Blob, b"body\n").to_hex(),
            document: doc_id.clone(),
            location: "Tracked".into(),
        },
    );

    // Simulate `host.document_text` failing for a tracked document.
    host.texts.remove(&doc_id);
    let try_err = block_on(try_inspect_workspace(&mut host, None, &state, "ws"))
        .expect_err("try_inspect_workspace must propagate document_text error");
    assert!(matches!(try_err, GitError::Host(_)), "{try_err:?}");

    let inspection = block_on(inspect_workspace(&mut host, None, &state, "ws"));
    assert!(
        !inspection.changes.iter().any(|c| c.kind == "D"),
        "document_text failure must never produce a false D deletion: {:?}",
        inspection.changes
    );

    // `synchronize` must propagate `document_text` failure as Err(GitError::Host).
    host.set_config(Config {
        url: "https://example.test/org/repo.git".into(),
        branch: "main".into(),
        ..Config::default()
    });
    let sync_err = block_on(synchronize(&mut host, &Settings::default(), "ws"))
        .expect_err("document_text failure must fail sync");
    assert!(matches!(sync_err, GitError::Host(_)), "{sync_err:?}");

    // `config` must fail with Corrupt on malformed non-null JSON rather than
    // silently replacing baseline state with Data::default().
    host.data
        .insert("ws".into(), json!({ "config": 123, "state": "corrupt" }));
    let corrupt_err = block_on(resolve_config(&mut host, &Settings::default(), "ws"))
        .expect_err("corrupt JSON in data_get must fail with Corrupt");
    assert!(
        matches!(corrupt_err, GitError::Corrupt(_)),
        "expected Corrupt error, got: {corrupt_err:?}"
    );

    // `config` must propagate `data_get` host failures.
    host.fail_data_get_call = true;
    let host_err = block_on(resolve_config(&mut host, &Settings::default(), "ws"))
        .expect_err("data_get failure must propagate Host error");
    assert!(matches!(host_err, GitError::Host(_)), "{host_err:?}");
}
