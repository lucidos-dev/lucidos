use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::super::address::HttpsAddress;
use super::*;
use crate::https_fixture;

async fn status(address: SocketAddr, method: &str, target: &str, pass: Option<&str>) -> u16 {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let pass = pass.map_or(String::new(), |pass| format!("{PASS_HEADER}: {pass}\r\n"));
    let request = format!(
        "{method} {target} HTTP/1.1\r\nHost: bridge\r\n{pass}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    assert!(status == 200 || body.is_empty(), "{body}");
    status
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}");
}

#[tokio::test]
async fn only_the_reads_of_one_fetch_reach_the_origin() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let (root, origin) = (top.join("store"), top.join("origin.git"));
    std::fs::create_dir(&root).unwrap();
    let store = SourceStore { root };
    for repo in [&store.repository(), &origin] {
        git(&top, &["init", "-q", "--bare", repo.to_str().unwrap()]);
    }
    git(&origin, &["update-server-info"]);
    let (url, _server) = https_fixture::serve(&store, &origin, "reader:sentinel").await;
    let client = OriginClient::new(&store, HttpsAddress::parse(&url).unwrap()).unwrap();
    let forms = [("reader".to_string(), "sentinel".to_string())];
    let authorization = client.sign_in(&forms).await.unwrap();
    let bridge = Bridge::open(client, authorization).await.unwrap();
    let (address, pass) = (bridge.address, bridge.pass.clone());
    assert!(address.ip().is_loopback());

    let requests = || std::fs::read_to_string(top.join("requests")).unwrap();
    let refs = "/origin/info/refs?service=git-upload-pack";
    let pack = format!("/origin/objects/pack/pack-{}", "a".repeat(40));
    let before = requests();
    let asked = async {
        for wrong in [None, Some("0"), Some("")] {
            assert_eq!(status(address, "GET", refs, wrong).await, 403);
        }
        for (method, target) in [
            ("GET", "/origin/info/refs?service=git-receive-pack"),
            ("GET", "/origin/info/refs"),
            ("POST", "/origin/git-receive-pack"),
            ("POST", refs),
            ("PUT", "/origin/HEAD"),
            ("DELETE", "/origin/HEAD"),
            ("GET", "/origin/git-upload-pack"),
            ("GET", "/origin/config"),
            ("GET", "/origin/../other.git/HEAD"),
            ("GET", "/origin/objects/../../other.git/HEAD"),
            ("GET", "/origin/objects/%2e%2e/HEAD"),
            ("GET", "/origin/HEAD?x=1"),
            ("GET", "/origin/objects/info/http-alternates"),
            ("GET", "/origin/objects/info/alternates"),
            ("GET", &format!("{pack}.pack/..")),
            ("GET", "/other.git/HEAD"),
            ("GET", "/origin.git/HEAD"),
            ("GET", "http://127.0.0.1/other/HEAD"),
        ] {
            let got = status(address, method, target, Some(&pass)).await;
            assert_eq!(got, 404, "{method} {target}");
        }
        assert_eq!(requests(), before, "nothing reached the origin");

        for (target, expected) in [
            (refs.to_string(), 200),
            ("/origin/HEAD".into(), 200),
            (format!("{pack}.idx"), 404),
            (format!("/origin/objects/ab/{}", "c".repeat(38)), 404),
        ] {
            let got = status(address, "GET", &target, Some(&pass)).await;
            assert_eq!(got, expected, "{target}");
        }
        std::fs::write(top.join("status"), "500").unwrap();
        assert_eq!(status(address, "GET", refs, Some(&pass)).await, 502);
        std::fs::write(top.join("status"), "302").unwrap();
        assert_eq!(status(address, "GET", refs, Some(&pass)).await, 502);
        crate::tests::queue_connection(address)
    };
    let queued = tokio::select! {
        stream = asked => stream,
        never = bridge.serve() => match never {},
    };
    crate::tests::assert_bridge_closed(queued);
}

#[test]
fn a_cleanup_removes_no_settings_of_a_live_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceStore {
        root: dir.path().to_path_buf(),
    };
    let first = BridgeSettings::write(&store, "first").unwrap();
    let left = dir.path().join(CONFIG_DIR).join("left");
    std::fs::write(&left, "").unwrap();
    let second = BridgeSettings::write(&store, "second").unwrap();
    assert!(first.path().exists() && second.path().exists() && left.exists());
    drop((first, second));
    let third = BridgeSettings::write(&store, "third").unwrap();
    assert!(third.path().exists() && !left.exists());
}
