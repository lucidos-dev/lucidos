//! The loopback bridge of one fetch. Git speaks plain http to it, and it adds
//! the secret on the way to the confirmed address. Git never holds the secret.

use std::convert::Infallible;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use lucidos_owner_lock::{ConsumerLock, OwnerLock};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING,
    CONTENT_RANGE, CONTENT_TYPE, RANGE, USER_AGENT,
};
use reqwest::{Body, Method, StatusCode};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use super::signed_in::OriginClient;
use crate::SourceStore;

const PASS_HEADER: &str = "x-lucidos-bridge";
const MOUNT: &str = "/origin";
const CONFIG_DIR: &str = "bridge";
const LOCK_FILE: &str = "lock";
const GIT_PROTOCOL: HeaderName = HeaderName::from_static("git-protocol");
const TO_ORIGIN: [HeaderName; 7] = [
    ACCEPT,
    ACCEPT_ENCODING,
    CONTENT_ENCODING,
    CONTENT_TYPE,
    GIT_PROTOCOL,
    RANGE,
    USER_AGENT,
];
const TO_GIT: [HeaderName; 3] = [CONTENT_ENCODING, CONTENT_RANGE, CONTENT_TYPE];

pub(super) struct Bridge {
    listener: TcpListener,
    address: SocketAddr,
    pass: String,
    upstream: Arc<Upstream>,
}

struct Upstream {
    origin: OriginClient,
    authorization: HeaderValue,
    pass: [u8; 32],
}

impl Bridge {
    pub(super) async fn open(origin: OriginClient, authorization: HeaderValue) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let random: [u8; 32] = rand::random();
        let pass: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Self {
            address: listener.local_addr()?,
            listener,
            upstream: Arc::new(Upstream {
                origin,
                authorization,
                pass: digest(pass.as_bytes()),
            }),
            pass,
        })
    }

    /// The settings that send Git's fetch of `url` through this bridge.
    pub(super) fn settings(&self, store: &SourceStore, url: &str) -> io::Result<BridgeSettings> {
        let here = format!("http://{}{MOUNT}", self.address);
        BridgeSettings::write(
            store,
            &format!(
                "[url \"{here}\"]\n\tinsteadOf = \"{url}\"\n\
                 [http]\n\tproxy =\n\tfollowRedirects = false\n\
                 [http \"{here}\"]\n\textraHeader = \"{PASS_HEADER}: {}\"\n",
                self.pass
            ),
        )
    }

    /// Answer until dropped. The port and each open request go with the future.
    pub(super) async fn serve(self) -> Infallible {
        let mut open = JoinSet::new();
        loop {
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let upstream = Arc::clone(&self.upstream);
                        open.spawn(async move {
                            let answer = service_fn(move |request| {
                                let upstream = Arc::clone(&upstream);
                                async move { Ok::<_, Infallible>(upstream.answer(request).await) }
                            });
                            // Git reports a broken connection itself.
                            let _ = hyper::server::conn::http1::Builder::new()
                                .serve_connection(TokioIo::new(stream), answer)
                                .await;
                        });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                },
                Some(_) = open.join_next() => (),
            }
        }
    }
}

impl Upstream {
    async fn answer(&self, request: Request<Incoming>) -> Response<Body> {
        let shown = request.headers().get(PASS_HEADER);
        if shown.is_none_or(|pass| digest(pass.as_bytes()) != self.pass) {
            return empty(StatusCode::FORBIDDEN);
        }
        let (parts, body) = request.into_parts();
        let Some(rest) = readable(&parts.method, &parts.uri) else {
            return empty(StatusCode::NOT_FOUND);
        };
        let url = format!("{}{rest}", self.origin.address.as_str());
        let mut forward = self
            .origin
            .http
            .request(parts.method.clone(), url)
            .headers(only(&parts.headers, &TO_ORIGIN))
            .header(AUTHORIZATION, &self.authorization);
        if parts.method == Method::POST {
            forward = forward.body(Body::wrap(body));
        }
        let Ok(response) = forward.send().await else {
            return empty(StatusCode::BAD_GATEWAY);
        };
        match response.status() {
            status @ (StatusCode::OK | StatusCode::PARTIAL_CONTENT) => {
                let headers = only(response.headers(), &TO_GIT);
                let mut answer = Response::new(Body::from(response));
                *answer.status_mut() = status;
                *answer.headers_mut() = headers;
                answer
            }
            // Git's plain file protocol looks for an object in several places.
            status @ (StatusCode::NOT_FOUND | StatusCode::RANGE_NOT_SATISFIABLE) => empty(status),
            _ => empty(StatusCode::BAD_GATEWAY),
        }
    }
}

/// The part of a request after the repository address, when it only reads. Git's
/// lists of alternates are not on the list: they name other repositories.
fn readable<'a>(method: &Method, uri: &'a hyper::Uri) -> Option<&'a str> {
    let rest = uri.path_and_query()?.as_str().strip_prefix(MOUNT)?;
    let reads = if method == Method::POST {
        rest == "/git-upload-pack"
    } else if method == Method::GET {
        matches!(
            rest,
            "/info/refs?service=git-upload-pack" | "/HEAD" | "/objects/info/packs"
        ) || rest.strip_prefix("/objects/").is_some_and(is_object_file)
    } else {
        false
    };
    reads.then_some(rest)
}

fn is_object_file(path: &str) -> bool {
    let hex = |text: &str, lengths: [usize; 2]| {
        lengths.contains(&text.len())
            && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    match path.split_once('/') {
        Some(("pack", file)) => file
            .strip_prefix("pack-")
            .and_then(|file| file.strip_suffix(".pack").or(file.strip_suffix(".idx")))
            .is_some_and(|id| hex(id, [40, 64])),
        Some((folder, file)) => hex(folder, [2, 2]) && hex(file, [38, 62]),
        None => false,
    }
}

fn digest(text: &[u8]) -> [u8; 32] {
    Sha256::digest(text).into()
}

fn only(headers: &HeaderMap, names: &[HeaderName]) -> HeaderMap {
    names
        .iter()
        .filter_map(|name| Some((name.clone(), headers.get(name)?.clone())))
        .collect()
}

fn empty(status: StatusCode) -> Response<Body> {
    let mut answer = Response::new(Body::from(""));
    *answer.status_mut() = status;
    answer
}

/// The Git config file of one bridged fetch, readable by the owner alone.
///
/// INVARIANT: `file` drops before the lock, so a cleanup sees no live file.
pub(super) struct BridgeSettings {
    file: tempfile::NamedTempFile,
    _live: ConsumerLock,
}

impl BridgeSettings {
    fn write(store: &SourceStore, text: &str) -> io::Result<Self> {
        let dir = store.root().join(CONFIG_DIR);
        std::fs::create_dir_all(&dir)?;
        let lock = dir.join(LOCK_FILE);
        // A crash leaves its file behind. Nobody holds the lock then.
        if let Some(_alone) = OwnerLock::try_acquire(&lock)? {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.file_name() != LOCK_FILE {
                    std::fs::remove_file(entry.path())?;
                }
            }
        }
        let live = ConsumerLock::acquire(&lock)?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(text.as_bytes())?;
        file.flush()?;
        Ok(Self { file, _live: live })
    }

    pub(super) fn path(&self) -> &std::path::Path {
        self.file.path()
    }
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;
