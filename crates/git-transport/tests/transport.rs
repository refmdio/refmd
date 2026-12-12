use std::process::Command;

use refmd_git_transport::ssh::{GitSshService, SshGitExecRequest, ssh_git_exec};
use refmd_git_transport::ssh_keys::{SshKeyKind, SshKeyPair};
use refmd_git_transport::{TokioTcpByteStream, TransportError};

#[test]
fn openssh_p384_and_ed25519_keygen_round_trip() {
    for kind in [SshKeyKind::EcdsaP384, SshKeyKind::Ed25519] {
        let pair = SshKeyPair::generate(kind, "test@refmd").expect("generate key");
        let generated = pair.to_generated().expect("serialize");
        assert!(
            generated
                .public_key_openssh
                .starts_with(kind.ssh_algorithm())
        );
        assert!(generated.fingerprint.starts_with("SHA256:"));
        assert!(
            generated
                .private_key_openssh
                .contains("BEGIN OPENSSH PRIVATE KEY")
        );

        let parsed =
            SshKeyPair::parse_openssh_private_key(&generated.private_key_openssh).expect("parse");
        assert_eq!(parsed.algorithm(), pair.algorithm());
        assert_eq!(parsed.public_key_blob(), pair.public_key_blob());
        assert_eq!(parsed.fingerprint(), pair.fingerprint());

        // Verify ssh-keygen itself accepts our generated OpenSSH private & public key!
        if Command::new("ssh-keygen").arg("-?").output().is_ok() {
            let dir = std::env::temp_dir().join(format!(
                "refmd-ssh-keytest-{}-{}",
                std::process::id(),
                kind.ssh_algorithm()
            ));
            let _ = std::fs::create_dir_all(&dir);
            let pub_path = dir.join("id.pub");
            std::fs::write(&pub_path, format!("{}\n", generated.public_key_openssh)).unwrap();
            let out = Command::new("ssh-keygen")
                .args(["-lf", pub_path.to_str().unwrap()])
                .output()
                .expect("ssh-keygen -lf");
            assert!(
                out.status.success(),
                "ssh-keygen rejected our public key: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                stdout.contains(&generated.fingerprint),
                "fingerprint mismatch: ours={} ssh-keygen={stdout}",
                generated.fingerprint
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[tokio::test]
async fn real_openssh_mlkem768_p384_and_ed25519_git_upload_pack() {
    if !std::path::Path::new("/usr/bin/sshd").exists()
        || Command::new("git").arg("--version").output().is_err()
    {
        return;
    }

    let dir = std::env::temp_dir().join(format!("refmd-sshd-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Create a bare git repository with one commit.
    let repo_dir = dir.join("notes.git");
    let work_dir = dir.join("work");
    assert!(
        Command::new("git")
            .args(["init", "--bare", repo_dir.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["init", work_dir.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(work_dir.join("README.md"), "# Hello PQC SSH\n").unwrap();
    for args in [
        &["config", "user.name", "RefMD"][..],
        &["config", "user.email", "refmd@localhost"][..],
        &["add", "README.md"][..],
        &["commit", "-m", "init"][..],
        &["branch", "-M", "main"][..],
        &["remote", "add", "origin", repo_dir.to_str().unwrap()][..],
        &["push", "origin", "main"][..],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&work_dir)
                .args(args)
                .status()
                .unwrap()
                .success(),
            "git {:?} failed",
            args
        );
    }

    // Generate P-384 host key and both P-384 + Ed25519 user keys.
    let host_key_path = dir.join("ssh_host_ecdsa_key");
    assert!(
        Command::new("ssh-keygen")
            .args([
                "-t",
                "ecdsa",
                "-b",
                "384",
                "-N",
                "",
                "-f",
                host_key_path.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );

    let p384_user = SshKeyPair::generate(SshKeyKind::EcdsaP384, "p384@refmd").unwrap();
    let ed25519_user = SshKeyPair::generate(SshKeyKind::Ed25519, "ed25519@refmd").unwrap();

    let auth_keys = dir.join("authorized_keys");
    std::fs::write(
        &auth_keys,
        format!(
            "{}\n{}\n",
            p384_user.to_openssh_public_key(),
            ed25519_user.to_openssh_public_key()
        ),
    )
    .unwrap();

    // Pick an available loopback port.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let sshd_config = dir.join("sshd_config");
    let pid_file = dir.join("sshd.pid");
    std::fs::write(
        &sshd_config,
        format!(
            "Port {port}\n\
             ListenAddress 127.0.0.1\n\
             HostKey {}\n\
             AuthorizedKeysFile {}\n\
             PidFile {}\n\
             PubkeyAuthentication yes\n\
             PasswordAuthentication no\n\
             KbdInteractiveAuthentication no\n\
             UsePAM no\n\
             StrictModes no\n\
             AcceptEnv GIT_PROTOCOL\n",
            host_key_path.display(),
            auth_keys.display(),
            pid_file.display()
        ),
    )
    .unwrap();

    let mut sshd = Command::new("/usr/bin/sshd")
        .args(["-D", "-e", "-f", sshd_config.to_str().unwrap()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn sshd");

    // Wait for sshd to start listening.
    let mut ready = false;
    for _ in 0..40 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(ready, "sshd did not start listening on port {port}");

    let user = std::env::var("USER").unwrap_or_else(|_| "root".into());

    // 1. First connection without pinned fingerprint MUST stop with UntrustedHostKey.
    let mut s1 = TokioTcpByteStream::connect("127.0.0.1", port)
        .await
        .unwrap();
    let err = ssh_git_exec(
        &mut s1,
        &SshGitExecRequest {
            username: &user,
            key: &p384_user,
            expected_host_fingerprint: None,
            service: GitSshService::UploadPack,
            repo_path: repo_dir.to_str().unwrap(),
            protocol_v2: true,
            stdin: b"0000",
        },
    )
    .await
    .expect_err("expected UntrustedHostKey on first connect");
    let pinned_fp = match err {
        TransportError::UntrustedHostKey {
            algorithm,
            fingerprint,
            ..
        } => {
            assert_eq!(algorithm, "ecdsa-sha2-nistp384");
            fingerprint
        }
        other => panic!("expected UntrustedHostKey, got {other:?}"),
    };

    // 2. Connect with pinned fingerprint + P-384 key + git-upload-pack (v2 ls-refs)!
    let mut s2 = TokioTcpByteStream::connect("127.0.0.1", port)
        .await
        .unwrap();
    let ls_refs = b"0014command=ls-refs\n0001001bref-prefix refs/heads/\n00000000";
    let res = ssh_git_exec(
        &mut s2,
        &SshGitExecRequest {
            username: &user,
            key: &p384_user,
            expected_host_fingerprint: Some(&pinned_fp),
            service: GitSshService::UploadPack,
            repo_path: repo_dir.to_str().unwrap(),
            protocol_v2: true,
            stdin: ls_refs,
        },
    )
    .await
    .expect("P-384 + ML-KEM-768+X25519 git-upload-pack");
    assert_eq!(res.exit_status, 0, "stderr: {}", res.stderr);
    assert_eq!(
        res.kex_algorithm, "mlkem768x25519-sha256",
        "expected OpenSSH 10 to negotiate PQC hybrid mlkem768x25519-sha256!"
    );
    let stdout_str = String::from_utf8_lossy(&res.stdout);
    assert!(
        stdout_str.contains("refs/heads/main"),
        "expected refs/heads/main in upload-pack output, got: {stdout_str:?}"
    );

    // 3. Also verify Ed25519 compatibility key works against real OpenSSH!
    let mut s3 = TokioTcpByteStream::connect("127.0.0.1", port)
        .await
        .unwrap();
    let res2 = ssh_git_exec(
        &mut s3,
        &SshGitExecRequest {
            username: &user,
            key: &ed25519_user,
            expected_host_fingerprint: Some(&pinned_fp),
            service: GitSshService::UploadPack,
            repo_path: repo_dir.to_str().unwrap(),
            protocol_v2: true,
            stdin: ls_refs,
        },
    )
    .await
    .expect("Ed25519 compat key git-upload-pack");
    assert_eq!(res2.exit_status, 0);
    assert!(String::from_utf8_lossy(&res2.stdout).contains("refs/heads/main"));

    let _ = sshd.kill();
    let _ = sshd.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn pure_rust_tls13_pq_http1_round_trip() {
    use std::io::{Read, Write};
    use std::sync::Arc;

    use refmd_git_transport::tls_http::{TlsHttpRequest, https_request, tls_config_with_roots};
    use rustls::{RootCertStore, ServerConfig, ServerConnection};
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};

    if Command::new("openssl").arg("version").output().is_err() {
        return;
    }

    let dir = std::env::temp_dir().join(format!("refmd-tls-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Generate ephemeral P-384 CA + leaf cert for `git.local` (webpki requires CA:FALSE leaf).
    let ca_key_pem = dir.join("ca.key");
    let ca_cert_pem = dir.join("ca.pem");
    let ca_cert_der = dir.join("ca.der");
    let leaf_key_pem = dir.join("leaf.key");
    let leaf_csr_pem = dir.join("leaf.csr");
    let leaf_cert_pem = dir.join("leaf.pem");
    let leaf_cert_der = dir.join("leaf.der");
    let leaf_key_der = dir.join("leaf.key.der");
    let leaf_ext = dir.join("leaf.ext");
    std::fs::write(
        &leaf_ext,
        "basicConstraints=critical,CA:FALSE\n\
         keyUsage=critical,digitalSignature\n\
         extendedKeyUsage=serverAuth\n\
         subjectAltName=DNS:git.local\n",
    )
    .unwrap();

    for args in [
        vec![
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:secp384r1",
            "-nodes",
            "-keyout",
            ca_key_pem.to_str().unwrap(),
            "-out",
            ca_cert_pem.to_str().unwrap(),
            "-subj",
            "/CN=RefMD Test CA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign",
            "-days",
            "1",
        ],
        vec![
            "x509",
            "-in",
            ca_cert_pem.to_str().unwrap(),
            "-outform",
            "DER",
            "-out",
            ca_cert_der.to_str().unwrap(),
        ],
        vec![
            "req",
            "-new",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:secp384r1",
            "-nodes",
            "-keyout",
            leaf_key_pem.to_str().unwrap(),
            "-out",
            leaf_csr_pem.to_str().unwrap(),
            "-subj",
            "/CN=git.local",
        ],
        vec![
            "x509",
            "-req",
            "-in",
            leaf_csr_pem.to_str().unwrap(),
            "-CA",
            ca_cert_pem.to_str().unwrap(),
            "-CAkey",
            ca_key_pem.to_str().unwrap(),
            "-CAcreateserial",
            "-extfile",
            leaf_ext.to_str().unwrap(),
            "-out",
            leaf_cert_pem.to_str().unwrap(),
            "-days",
            "1",
        ],
        vec![
            "x509",
            "-in",
            leaf_cert_pem.to_str().unwrap(),
            "-outform",
            "DER",
            "-out",
            leaf_cert_der.to_str().unwrap(),
        ],
        vec![
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-in",
            leaf_key_pem.to_str().unwrap(),
            "-outform",
            "DER",
            "-out",
            leaf_key_der.to_str().unwrap(),
        ],
    ] {
        assert!(
            Command::new("openssl")
                .args(&args)
                .status()
                .unwrap()
                .success(),
            "openssl {args:?} failed"
        );
    }

    let ca_cert = CertificateDer::from(std::fs::read(&ca_cert_der).unwrap());
    let leaf_cert = CertificateDer::from(std::fs::read(&leaf_cert_der).unwrap());
    let key = PrivateKeyDer::Pkcs8(std::fs::read(&leaf_key_der).unwrap().into());

    let provider = Arc::new(rustls_pq_rustcrypto::provider());
    let server_cfg = Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf_cert, ca_cert.clone()], key)
            .unwrap(),
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let server_thread = std::thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        let mut conn = ServerConnection::new(server_cfg).unwrap();
        let mut stream = rustls::Stream::new(&mut conn, &mut tcp);
        let mut req_buf = [0u8; 4096];
        let n = stream.read(&mut req_buf).unwrap();
        let req_str = String::from_utf8_lossy(&req_buf[..n]).into_owned();
        assert!(
            req_str.starts_with("GET /org/repo.git/info/refs?service=git-upload-pack HTTP/1.1")
        );
        assert!(req_str.contains("Authorization: Bearer secret-pat"));
        let kex_name = format!("{:?}", stream.conn.negotiated_key_exchange_group());
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-git-upload-pack-advertisement\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            kex_name.len(),
            kex_name
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let mut roots = RootCertStore::empty();
    roots.add(ca_cert).unwrap();
    let client_cfg = tls_config_with_roots(roots).unwrap();

    let mut client_stream = TokioTcpByteStream::connect("127.0.0.1", port)
        .await
        .unwrap();
    let resp = https_request(
        &mut client_stream,
        &TlsHttpRequest {
            method: "GET".into(),
            host: "git.local".into(),
            port,
            path_and_query: "/org/repo.git/info/refs?service=git-upload-pack".into(),
            headers: vec![("Authorization".into(), "Bearer secret-pat".into())],
            body: Vec::new(),
        },
        client_cfg,
    )
    .await
    .expect("pure-Rust TLS 1.3 PQ HTTP/1.1 request");

    server_thread.join().unwrap();
    assert_eq!(resp.status, 200);
    let body = String::from_utf8_lossy(&resp.body);
    assert!(
        body.to_ascii_lowercase().contains("x25519mlkem768"),
        "expected post-quantum hybrid X25519MLKEM768 TLS KEX, got: {body}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
