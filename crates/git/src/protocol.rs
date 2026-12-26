//! The Git smart HTTP protocol (gitprotocol-http, gitprotocol-v2,
//! gitprotocol-pack) over the host's `network.fetch`.

use std::collections::BTreeMap;

use base64ct::{Base64, Encoding as _};

use crate::GitError;
use crate::config::{Config, RemoteTarget, SshTarget};
use crate::host::{Host, HttpRequest, HttpResponse, SshExecRequest, parse_http_date};
use crate::object::{Object, ObjectId, Store};
use crate::pack;
use crate::pkt::{self, Packet, Reader};

const AGENT: &str = "agent=refmd-git/0.1";

/// How a client authenticates to the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Auth {
    None,
    Basic { username: String, password: String },
    Bearer(String),
}

impl Auth {
    fn header(&self) -> Option<(String, String)> {
        match self {
            Self::None => None,
            Self::Basic { username, password } => Some((
                "Authorization".into(),
                format!(
                    "Basic {}",
                    Base64::encode_string(format!("{username}:{password}").as_bytes())
                ),
            )),
            Self::Bearer(token) => Some(("Authorization".into(), format!("Bearer {token}"))),
        }
    }
}

/// How much history to fetch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    /// Only the wanted commit.
    One,
    /// The commits made at or after a time, in seconds since the Unix epoch.
    Since(i64),
}

/// What the server announced for `git-upload-pack`.
#[derive(Clone, Debug)]
enum Advertisement {
    /// Protocol version 2, with its capabilities.
    V2(Vec<String>),
    /// The original protocol, with its references and capabilities.
    V0 {
        refs: BTreeMap<String, ObjectId>,
        capabilities: Vec<String>,
    },
}

/// Transport backend for a [`Remote`].
enum RemoteBackend {
    Https {
        url: String,
        auth: Auth,
    },
    Ssh {
        target: SshTarget,
        private_key: Option<String>,
        host_key_fingerprint: Option<String>,
    },
}

/// A repository on a smart HTTP or SSH Git server.
pub struct Remote {
    backend: RemoteBackend,
    /// The latest `Date` header the server sent, in seconds since the Unix
    /// epoch, which dates new commits.
    pub server_time: Option<i64>,
}

impl Remote {
    pub fn new(url: &str, auth: Auth) -> Self {
        Self {
            backend: RemoteBackend::Https {
                url: url.trim_end_matches('/').to_owned(),
                auth,
            },
            server_time: None,
        }
    }

    /// Constructs a [`Remote`] for either HTTPS (PAT) or SSH (SSH key) from a
    /// validated [`Config`] and device-stored secret.
    pub fn from_config(config: &Config, secret: Option<String>) -> Result<Self, GitError> {
        match config
            .target()
            .map_err(|msg| GitError::Host(format!("invalid repository configuration: {msg}")))?
        {
            RemoteTarget::Https(url) => Ok(Self::new(&url, config.auth(secret))),
            RemoteTarget::Ssh(target) => Ok(Self {
                backend: RemoteBackend::Ssh {
                    target,
                    private_key: secret,
                    host_key_fingerprint: config.host_key_fingerprint.clone(),
                },
                server_time: None,
            }),
        }
    }

    async fn request(
        &mut self,
        host: &mut dyn Host,
        method: &'static str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<HttpResponse, GitError> {
        let RemoteBackend::Https { url, auth } = &self.backend else {
            return Err(GitError::protocol("HTTP request on SSH remote"));
        };
        let mut all: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        all.extend(auth.header());
        all.push(("User-Agent".into(), "git/2.0 (refmd-git)".into()));
        let request = HttpRequest {
            url: format!("{url}/{path}"),
            method,
            headers: all,
            body,
        };
        let response = host.fetch(&request).await?;
        if let Some(time) = response.header("date").and_then(parse_http_date) {
            self.server_time = Some(time);
        }
        match response.status {
            200 => Ok(response),
            401 | 403 => Err(GitError::Unauthorized),
            status => Err(GitError::Http(status)),
        }
    }

    async fn ssh_exec(
        &self,
        host: &mut dyn Host,
        service: &'static str,
        protocol_v2: bool,
        stdin: Vec<u8>,
    ) -> Result<Vec<u8>, GitError> {
        let RemoteBackend::Ssh {
            target,
            private_key,
            host_key_fingerprint,
        } = &self.backend
        else {
            return Err(GitError::protocol("SSH exec on HTTPS remote"));
        };
        let Some(private_key) = private_key.as_ref().filter(|k| !k.trim().is_empty()) else {
            return Err(GitError::Unauthorized);
        };
        let resp = host
            .ssh_exec(&SshExecRequest {
                host: target.host.clone(),
                port: target.port,
                username: target.username.clone(),
                private_key: private_key.clone(),
                expected_host_fingerprint: host_key_fingerprint.clone(),
                service,
                repo_path: target.repo_path.clone(),
                protocol_v2,
                stdin,
            })
            .await?;
        if resp.exit_status != 0 && resp.stdout.is_empty() {
            let err = resp.stderr.trim();
            return Err(GitError::remote(if err.is_empty() {
                format!("{service} exited with status {}", resp.exit_status)
            } else {
                err.to_owned()
            }));
        }
        Ok(resp.stdout)
    }

    async fn advertisement(
        &mut self,
        host: &mut dyn Host,
        service: &str,
        version_two: bool,
    ) -> Result<Vec<u8>, GitError> {
        let headers: &[(&str, &str)] = if version_two {
            &[("Git-Protocol", "version=2")]
        } else {
            &[]
        };
        let response = self
            .request(
                host,
                "GET",
                &format!("info/refs?service={service}"),
                headers,
                None,
            )
            .await?;
        let expected = format!("application/x-{service}-advertisement");
        if response
            .header("content-type")
            .map(|value| value.split(';').next().unwrap_or("").trim())
            != Some(expected.as_str())
        {
            return Err(GitError::protocol("the server does not support smart HTTP"));
        }
        Ok(response.body)
    }

    async fn upload_advertisement(
        &mut self,
        host: &mut dyn Host,
    ) -> Result<Advertisement, GitError> {
        let body = self.advertisement(host, "git-upload-pack", true).await?;
        let mut reader = Reader::new(&body);
        skip_service_line(&mut reader)?;
        let mut lines = Vec::new();
        while let Some(packet) = reader.next_packet()? {
            match packet {
                Packet::Data(payload) => lines.push(pkt::text(&payload).to_vec()),
                Packet::Flush => break,
                _ => return Err(GitError::protocol("unexpected packet in the advertisement")),
            }
        }
        if lines.first().map(Vec::as_slice) == Some(b"version 2") {
            let capabilities: Vec<String> = lines[1..]
                .iter()
                .map(|line| String::from_utf8_lossy(line).into_owned())
                .collect();
            check_object_format(&capabilities)?;
            return Ok(Advertisement::V2(capabilities));
        }
        let (refs, capabilities) = parse_v0_refs(&lines)?;
        check_object_format(&capabilities)?;
        Ok(Advertisement::V0 { refs, capabilities })
    }

    /// The commit at the tip of `refs/heads/{branch}`, or `None` if the branch
    /// does not exist, and whether the server speaks protocol version 2.
    pub async fn branch(
        &mut self,
        host: &mut dyn Host,
        branch: &str,
    ) -> Result<(Option<ObjectId>, UploadSession), GitError> {
        let name = format!("refs/heads/{branch}");
        if matches!(self.backend, RemoteBackend::Ssh { .. }) {
            let mut stdin = Vec::new();
            pkt::line(&mut stdin, "command=ls-refs");
            pkt::line(&mut stdin, AGENT);
            pkt::delimiter(&mut stdin);
            pkt::line(&mut stdin, &format!("ref-prefix {name}"));
            pkt::flush(&mut stdin);
            pkt::flush(&mut stdin);
            let stdout = self.ssh_exec(host, "git-upload-pack", true, stdin).await?;
            let mut reader = Reader::new(&stdout);
            let mut adv_lines = Vec::new();
            while let Some(packet) = reader.next_packet()? {
                match packet {
                    Packet::Data(payload) => adv_lines.push(pkt::text(&payload).to_vec()),
                    Packet::Flush => break,
                    _ => return Err(GitError::protocol("unexpected packet in SSH advertisement")),
                }
            }
            if adv_lines.first().map(Vec::as_slice) == Some(b"version 2") {
                let capabilities: Vec<String> = adv_lines[1..]
                    .iter()
                    .map(|line| String::from_utf8_lossy(line).into_owned())
                    .collect();
                check_object_format(&capabilities)?;
                let mut tip = None;
                while let Some(packet) = reader.next_packet()? {
                    match packet {
                        Packet::Data(payload) => {
                            let line = pkt::text(&payload);
                            let mut parts = line.split(|byte| *byte == b' ');
                            let (Some(id), Some(reference)) = (parts.next(), parts.next()) else {
                                continue;
                            };
                            if reference == name.as_bytes() && id != b"unborn" {
                                tip = Some(ObjectId::from_hex(id)?);
                            }
                        }
                        Packet::Flush | Packet::ResponseEnd => break,
                        Packet::Delimiter => {
                            return Err(GitError::protocol("unexpected delimiter"));
                        }
                    }
                }
                return Ok((
                    tip,
                    UploadSession {
                        version_two: true,
                        capabilities,
                    },
                ));
            }
            let (refs, capabilities) = parse_v0_refs(&adv_lines)?;
            check_object_format(&capabilities)?;
            return Ok((
                refs.get(&name).copied(),
                UploadSession {
                    version_two: false,
                    capabilities,
                },
            ));
        }
        match self.upload_advertisement(host).await? {
            Advertisement::V0 { refs, capabilities } => Ok((
                refs.get(&name).copied(),
                UploadSession {
                    version_two: false,
                    capabilities,
                },
            )),
            Advertisement::V2(capabilities) => {
                let mut body = Vec::new();
                pkt::line(&mut body, "command=ls-refs");
                pkt::line(&mut body, AGENT);
                if capabilities
                    .iter()
                    .any(|capability| capability.starts_with("object-format"))
                {
                    pkt::line(&mut body, "object-format=sha1");
                }
                pkt::delimiter(&mut body);
                pkt::line(&mut body, &format!("ref-prefix {name}"));
                pkt::flush(&mut body);
                let response = self.upload_request(host, body).await?;
                let mut reader = Reader::new(&response.body);
                let mut tip = None;
                while let Some(packet) = reader.next_packet()? {
                    match packet {
                        Packet::Data(payload) => {
                            let line = pkt::text(&payload);
                            let mut parts = line.split(|byte| *byte == b' ');
                            let (Some(id), Some(reference)) = (parts.next(), parts.next()) else {
                                continue;
                            };
                            if reference == name.as_bytes() && id != b"unborn" {
                                tip = Some(ObjectId::from_hex(id)?);
                            }
                        }
                        Packet::Flush | Packet::ResponseEnd => break,
                        Packet::Delimiter => {
                            return Err(GitError::protocol("unexpected delimiter"));
                        }
                    }
                }
                Ok((
                    tip,
                    UploadSession {
                        version_two: true,
                        capabilities,
                    },
                ))
            }
        }
    }

    async fn upload_request(
        &mut self,
        host: &mut dyn Host,
        body: Vec<u8>,
    ) -> Result<HttpResponse, GitError> {
        self.request(
            host,
            "POST",
            "git-upload-pack",
            &[
                ("Content-Type", "application/x-git-upload-pack-request"),
                ("Accept", "application/x-git-upload-pack-result"),
                ("Git-Protocol", "version=2"),
            ],
            Some(body),
        )
        .await
    }

    /// Fetches `want` with the history `depth` asks for, and returns the
    /// objects of the packfile.
    pub async fn fetch(
        &mut self,
        host: &mut dyn Host,
        session: &UploadSession,
        want: ObjectId,
        depth: Depth,
    ) -> Result<Store, GitError> {
        let mut body = Vec::new();
        let deepen = match depth {
            Depth::One => "deepen 1".to_owned(),
            Depth::Since(time) => format!("deepen-since {time}"),
        };
        if session.version_two {
            let fetch = session
                .capabilities
                .iter()
                .find_map(|capability| capability.strip_prefix("fetch"))
                .unwrap_or("");
            let shallow = fetch.split([' ', '=']).any(|feature| feature == "shallow");
            pkt::line(&mut body, "command=fetch");
            pkt::line(&mut body, AGENT);
            if session
                .capabilities
                .iter()
                .any(|capability| capability.starts_with("object-format"))
            {
                pkt::line(&mut body, "object-format=sha1");
            }
            pkt::delimiter(&mut body);
            pkt::line(&mut body, "no-progress");
            pkt::line(&mut body, "ofs-delta");
            if shallow {
                pkt::line(&mut body, &deepen);
            }
            pkt::line(&mut body, &format!("want {want}"));
            pkt::line(&mut body, "done");
            pkt::flush(&mut body);
            if matches!(self.backend, RemoteBackend::Ssh { .. }) {
                pkt::flush(&mut body);
                let stdout = self.ssh_exec(host, "git-upload-pack", true, body).await?;
                let after_adv = skip_first_flush(&stdout)?;
                read(&read_v2_packfile(after_adv)?)
            } else {
                let response = self.upload_request(host, body).await?;
                read(&read_v2_packfile(&response.body)?)
            }
        } else {
            let has = |name: &str| {
                session
                    .capabilities
                    .iter()
                    .any(|capability| capability == name)
            };
            let mut wanted = vec!["ofs-delta", "no-progress", AGENT];
            if has("side-band-64k") {
                wanted.push("side-band-64k");
            }
            let wanted: Vec<&str> = wanted
                .into_iter()
                .filter(|name| has(name) || name.starts_with("agent"))
                .collect();
            pkt::line(&mut body, &format!("want {want} {}", wanted.join(" ")));
            let can_deepen = match depth {
                Depth::One => has("shallow"),
                Depth::Since(_) => has("shallow") && has("deepen-since"),
            };
            if can_deepen {
                pkt::line(&mut body, &deepen);
            }
            pkt::flush(&mut body);
            pkt::line(&mut body, "done");
            if matches!(self.backend, RemoteBackend::Ssh { .. }) {
                let stdout = self.ssh_exec(host, "git-upload-pack", false, body).await?;
                let after_adv = skip_first_flush(&stdout)?;
                read(&read_v0_packfile(after_adv, has("side-band-64k"))?)
            } else {
                let response = self
                    .request(
                        host,
                        "POST",
                        "git-upload-pack",
                        &[
                            ("Content-Type", "application/x-git-upload-pack-request"),
                            ("Accept", "application/x-git-upload-pack-result"),
                        ],
                        Some(body),
                    )
                    .await?;
                read(&read_v0_packfile(&response.body, has("side-band-64k"))?)
            }
        }
    }

    /// Updates `refs/heads/{branch}` from `old` (zero to create it) to `new`,
    /// sending `objects`, and checks the server's report.
    pub async fn push(
        &mut self,
        host: &mut dyn Host,
        branch: &str,
        old: ObjectId,
        new: ObjectId,
        objects: &[Object],
    ) -> Result<(), GitError> {
        let is_ssh = matches!(self.backend, RemoteBackend::Ssh { .. });
        let body = if is_ssh {
            let mut flush = Vec::new();
            pkt::flush(&mut flush);
            self.ssh_exec(host, "git-receive-pack", false, flush)
                .await?
        } else {
            self.advertisement(host, "git-receive-pack", false).await?
        };
        let mut reader = Reader::new(&body);
        if !is_ssh {
            skip_service_line(&mut reader)?;
        }
        let mut lines = Vec::new();
        while let Some(Packet::Data(payload)) = reader.next_packet()? {
            lines.push(pkt::text(&payload).to_vec());
        }
        let (refs, capabilities) = parse_v0_refs(&lines)?;
        check_object_format(&capabilities)?;
        let name = format!("refs/heads/{branch}");
        if refs.get(&name).copied().unwrap_or(ObjectId::ZERO) != old {
            return Err(GitError::Rejected(
                "the branch moved; synchronize again".into(),
            ));
        }
        let has = |name: &str| capabilities.iter().any(|capability| capability == name);
        if !has("report-status") {
            return Err(GitError::protocol("the server does not report push status"));
        }
        let side_band = has("side-band-64k");
        let mut requested = vec!["report-status", AGENT];
        if side_band {
            requested.push("side-band-64k");
        }
        let mut request = Vec::new();
        let command = format!("{old} {new} {name}\0{}\n", requested.join(" "));
        pkt::data(&mut request, command.as_bytes());
        pkt::flush(&mut request);
        request.extend_from_slice(&pack::write(objects));
        let raw_report = if is_ssh {
            let stdout = self
                .ssh_exec(host, "git-receive-pack", false, request)
                .await?;
            skip_first_flush(&stdout)?.to_vec()
        } else {
            let response = self
                .request(
                    host,
                    "POST",
                    "git-receive-pack",
                    &[
                        ("Content-Type", "application/x-git-receive-pack-request"),
                        ("Accept", "application/x-git-receive-pack-result"),
                    ],
                    Some(request),
                )
                .await?;
            response.body
        };
        let report = if side_band {
            pkt::demultiplex(&mut Reader::new(&raw_report))?
        } else {
            raw_report
        };
        check_report(&report, &name)
    }
}

fn skip_first_flush(bytes: &[u8]) -> Result<&[u8], GitError> {
    let mut reader = Reader::new(bytes);
    while let Some(packet) = reader.next_packet()? {
        if matches!(packet, Packet::Flush) {
            return Ok(reader.rest());
        }
    }
    Err(GitError::protocol("missing flush after SSH advertisement"))
}

/// The capabilities of an upload-pack conversation.
pub struct UploadSession {
    version_two: bool,
    capabilities: Vec<String>,
}

/// Skips the `# service=` line and its flush, which smart HTTP servers send
/// before an advertisement.
fn skip_service_line(reader: &mut Reader<'_>) -> Result<(), GitError> {
    let rest = reader.rest();
    let mut probe = Reader::new(rest);
    if let Some(Packet::Data(payload)) = probe.next_packet()?
        && payload.starts_with(b"# service=")
    {
        if probe.next_packet()? != Some(Packet::Flush) {
            return Err(GitError::protocol("no flush after the service line"));
        }
        *reader = probe;
    }
    Ok(())
}

/// Parses `<id> <ref>` lines, the first with capabilities after a NUL.
fn parse_v0_refs(lines: &[Vec<u8>]) -> Result<(BTreeMap<String, ObjectId>, Vec<String>), GitError> {
    let mut refs = BTreeMap::new();
    let mut capabilities = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let (reference, extra) = match line.iter().position(|byte| *byte == 0) {
            Some(nul) => (&line[..nul], Some(&line[nul + 1..])),
            None => (&line[..], None),
        };
        if index == 0
            && let Some(extra) = extra
        {
            capabilities = String::from_utf8_lossy(extra)
                .split(' ')
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect();
        }
        let Some(space) = reference.iter().position(|byte| *byte == b' ') else {
            continue;
        };
        let name = String::from_utf8_lossy(&reference[space + 1..]).into_owned();
        if name == "capabilities^{}" {
            continue;
        }
        refs.insert(name, ObjectId::from_hex(&reference[..space])?);
    }
    Ok((refs, capabilities))
}

fn check_object_format(capabilities: &[String]) -> Result<(), GitError> {
    match capabilities
        .iter()
        .find_map(|capability| capability.strip_prefix("object-format="))
    {
        None | Some("sha1") => Ok(()),
        Some(other) => Err(GitError::Unsupported(format!(
            "the repository uses {other} object identifiers"
        ))),
    }
}

/// Finds the `packfile` section of a version 2 fetch response and returns its
/// bytes.
fn read_v2_packfile(body: &[u8]) -> Result<Vec<u8>, GitError> {
    let mut reader = Reader::new(body);
    while let Some(packet) = reader.next_packet()? {
        match packet {
            Packet::Data(payload) if pkt::text(&payload) == b"packfile" => {
                return pkt::demultiplex(&mut reader);
            }
            Packet::Data(payload) if payload.starts_with(b"ERR ") => {
                return Err(GitError::remote(
                    String::from_utf8_lossy(pkt::text(&payload[4..])).into_owned(),
                ));
            }
            _ => {}
        }
    }
    Err(GitError::protocol("no packfile in the response"))
}

/// Skips shallow and acknowledgment lines of a version 0 fetch response and
/// returns the packfile.
fn read_v0_packfile(body: &[u8], side_band: bool) -> Result<Vec<u8>, GitError> {
    let mut reader = Reader::new(body);
    loop {
        let rest = reader.rest();
        if rest.starts_with(b"PACK") {
            return Ok(rest.to_vec());
        }
        match reader.next_packet()? {
            Some(Packet::Data(payload)) => {
                let line = pkt::text(&payload);
                if line == b"NAK" || line.starts_with(b"ACK ") {
                    return if side_band {
                        pkt::demultiplex(&mut reader)
                    } else {
                        Ok(reader.rest().to_vec())
                    };
                }
                if line.starts_with(b"ERR ") {
                    return Err(GitError::remote(
                        String::from_utf8_lossy(&line[4..]).into_owned(),
                    ));
                }
            }
            Some(_) => {}
            None => return Err(GitError::protocol("no packfile in the response")),
        }
    }
}

fn read(pack: &[u8]) -> Result<Store, GitError> {
    pack::read(pack)
}

/// Checks a receive-pack report for `unpack ok` and `ok {reference}`.
fn check_report(report: &[u8], reference: &str) -> Result<(), GitError> {
    let mut reader = Reader::new(report);
    let mut unpacked = false;
    let mut updated = false;
    while let Some(packet) = reader.next_packet()? {
        let Packet::Data(payload) = packet else { break };
        let line = String::from_utf8_lossy(pkt::text(&payload)).into_owned();
        if line == "unpack ok" {
            unpacked = true;
        } else if let Some(reason) = line.strip_prefix("unpack ") {
            return Err(GitError::Rejected(reason.to_owned()));
        } else if line == format!("ok {reference}") {
            updated = true;
        } else if let Some(rest) = line.strip_prefix("ng ") {
            let reason = rest.strip_prefix(reference).unwrap_or(rest).trim();
            return Err(GitError::Rejected(reason.to_owned()));
        }
    }
    if unpacked && updated {
        Ok(())
    } else {
        Err(GitError::protocol("incomplete push report"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{Kind, Object};

    #[test]
    fn version_zero_advertisements_parse() {
        let id = "ce013625030ba8dba906f756967f9e9ca394464a";
        let lines = vec![
            format!("{id} HEAD\0multi_ack side-band-64k ofs-delta shallow object-format=sha1")
                .into_bytes(),
            format!("{id} refs/heads/main").into_bytes(),
        ];
        let (refs, capabilities) = parse_v0_refs(&lines).unwrap();
        assert_eq!(refs["refs/heads/main"].to_hex(), id);
        assert!(capabilities.contains(&"side-band-64k".to_owned()));
        assert!(check_object_format(&capabilities).is_ok());
        assert_eq!(
            check_object_format(&["object-format=sha256".to_owned()]),
            Err(GitError::Unsupported(
                "the repository uses sha256 object identifiers".into()
            ))
        );
        // An empty repository advertises its capabilities on a placeholder.
        let empty =
            vec![format!("{} capabilities^{{}}\0report-status", "0".repeat(40)).into_bytes()];
        let (refs, capabilities) = parse_v0_refs(&empty).unwrap();
        assert!(refs.is_empty());
        assert_eq!(capabilities, ["report-status"]);
    }

    #[test]
    fn packfiles_are_found_in_fetch_responses() {
        let pack = pack::write(&[Object::new(Kind::Blob, b"x".to_vec())]);
        let mut v2 = Vec::new();
        pkt::line(&mut v2, "shallow-info");
        pkt::line(&mut v2, &format!("shallow {}", ObjectId::ZERO));
        pkt::delimiter(&mut v2);
        pkt::line(&mut v2, "packfile");
        let mut banded = vec![1];
        banded.extend_from_slice(&pack);
        pkt::data(&mut v2, &banded);
        pkt::data(&mut v2, b"\x02Counting objects");
        pkt::flush(&mut v2);
        assert_eq!(read_v2_packfile(&v2).unwrap(), pack);

        let mut v0 = Vec::new();
        pkt::line(&mut v0, &format!("shallow {}", ObjectId::ZERO));
        pkt::flush(&mut v0);
        pkt::line(&mut v0, "NAK");
        pkt::data(&mut v0, &banded);
        pkt::flush(&mut v0);
        assert_eq!(read_v0_packfile(&v0, true).unwrap(), pack);
        let mut plain = Vec::new();
        pkt::line(&mut plain, "NAK");
        plain.extend_from_slice(&pack);
        assert_eq!(read_v0_packfile(&plain, false).unwrap(), pack);
    }

    #[test]
    fn push_reports_are_checked() {
        let report = |lines: &[&str]| {
            let mut out = Vec::new();
            for line in lines {
                pkt::line(&mut out, line);
            }
            pkt::flush(&mut out);
            out
        };
        assert!(
            check_report(
                &report(&["unpack ok", "ok refs/heads/main"]),
                "refs/heads/main"
            )
            .is_ok()
        );
        assert_eq!(
            check_report(
                &report(&["unpack ok", "ng refs/heads/main non-fast-forward"]),
                "refs/heads/main"
            ),
            Err(GitError::Rejected("non-fast-forward".into()))
        );
        assert!(check_report(&report(&["unpack index-pack failed"]), "refs/heads/main").is_err());
    }

    #[test]
    fn authorization_headers() {
        assert_eq!(
            Auth::Basic {
                username: "user".into(),
                password: "pass".into()
            }
            .header()
            .unwrap()
            .1,
            "Basic dXNlcjpwYXNz"
        );
        assert_eq!(Auth::Bearer("t".into()).header().unwrap().1, "Bearer t");
        assert_eq!(Auth::None.header(), None);
    }
}
