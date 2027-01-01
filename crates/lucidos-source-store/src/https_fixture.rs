use crate::SourceStore;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};

const SERVER: &str = r#"
import base64, http.server, os, pathlib, ssl, subprocess, time
p = pathlib.Path
p('ca.ext').write_text('[req]\ndistinguished_name=dn\nx509_extensions=x\n[dn]\n[x]\nbasicConstraints=critical,CA:TRUE\n')
p('leaf.ext').write_text('subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\n')
def openssl(*args): subprocess.run(['openssl',*args], check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
for name in ('ca.key','key'): openssl('ecparam','-name','prime256v1','-genkey','-noout','-out',name)
openssl('req','-x509','-new','-key','ca.key','-days','2','-subj','/CN=fixture CA','-config','ca.ext','-out','ca.pem')
openssl('req','-new','-key','key','-subj','/CN=localhost','-config','ca.ext','-out','leaf.csr')
openssl('x509','-req','-in','leaf.csr','-CA','ca.pem','-CAkey','ca.key','-set_serial','2','-days','1','-extfile','leaf.ext','-out','leaf.pem')
class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args): pass
    def answer(self, status, headers={}, body=b''):
        self.send_response(status)
        for name, value in headers.items(): self.send_header(name, value)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def refused(self):
        auth = self.headers.get('Authorization')
        with open('requests','a') as log: print(self.command, self.path, bool(auth), file=log)
        if auth and '/info/refs' in self.path:
            with open('attempts','a') as log: print('attempt', file=log)
        if auth and self.path.startswith('/outside'):
            p('disclosed').touch()
        if auth and p('redirect').exists():
            self.answer(302, {'Location': '/outside/info/refs'})
        elif p('status').exists() and (auth or not p('status-signed-in').exists()):
            self.answer(int(p('status').read_text()))
        elif auth != 'Basic ' + base64.b64encode(p('expected').read_bytes()).decode():
            self.answer(401, {'WWW-Authenticate': 'Basic realm="fixture"'})
        else:
            while p('hold').exists() and '/info/refs' not in self.path:
                p('held').touch()
                time.sleep(0.02)
            return False
        return True
    def do_GET(self):
        if self.refused(): return
        if p('smart').exists(): self.backend(b'')
        elif p('alternate').exists() and self.path.startswith('/origin.git/objects/'):
            if self.path.endswith('/info/http-alternates'):
                p('offered').touch()
                self.answer(200, {}, f'https://127.0.0.1:{s.server_port}/outside/objects\n'.encode())
            else: self.send_error(404)
        elif self.path.startswith('/origin.git/'):
            super().do_GET()
        else: self.send_error(404)
    def do_POST(self):
        body = b''
        if self.headers.get('Transfer-Encoding') == 'chunked':
            while size := int(self.rfile.readline(), 16):
                body += self.rfile.read(size)
                self.rfile.readline()
            self.rfile.readline()
        else: body = self.rfile.read(int(self.headers['Content-Length']))
        if not self.refused(): self.backend(body)
    def backend(self, body):
        path, _, query = self.path.partition('?')
        env = dict(os.environ, GIT_PROJECT_ROOT=os.getcwd(), GIT_HTTP_EXPORT_ALL='1', PATH_INFO=path, QUERY_STRING=query,
            REQUEST_METHOD=self.command, CONTENT_TYPE=self.headers.get('Content-Type',''), CONTENT_LENGTH=str(len(body)),
            HTTP_CONTENT_ENCODING=self.headers.get('Content-Encoding',''), GIT_PROTOCOL=self.headers.get('Git-Protocol',''))
        out = subprocess.run(['git','http-backend'], input=body, env=env, stdout=subprocess.PIPE).stdout
        head, _, rest = out.partition(b'\r\n\r\n')
        headers = dict(line.split(': ',1) for line in head.decode().split('\r\n'))
        self.answer(int(headers.pop('Status','200').split()[0]), headers, rest)
class Server(http.server.ThreadingHTTPServer):
    def handle_error(self, *args): pass
s = Server(('127.0.0.1',0),Handler)
c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
c.load_cert_chain('leaf.pem','key')
s.socket = c.wrap_socket(s.socket,server_side=True)
print(s.server_port,flush=True)
s.serve_forever()
"#;

/// Serve a disposable bare origin.git, whose sign-in is `expected`. Only its test
/// store trusts this CA. Files beside the origin change how it answers:
///
/// - `smart` runs `git http-backend`, and the default serves plain files.
/// - `status` holds an HTTP status for every request, or only for signed-in ones
///   when `status-signed-in` is there too.
/// - `hold` keeps each signed-in request after `info/refs` waiting, and `held`
///   then says that one waits.
/// - `redirect` and `alternate` point at `/outside`, and `disclosed` appears if
///   a credential goes there.
pub async fn serve(
    store: &SourceStore,
    origin: &Path,
    expected: &str,
) -> (String, tokio::process::Child) {
    let dir = origin.parent().unwrap();
    std::fs::write(dir.join("expected"), expected).unwrap();
    let mut server = tokio::process::Command::new("python3")
        .args(["-I", "-c", SERVER])
        .current_dir(dir)
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    let port = lines.next_line().await.unwrap().unwrap();
    let url = format!("https://127.0.0.1:{port}/origin.git");
    store
        .git_text(&[
            "config",
            "http.sslCAInfo",
            dir.join("ca.pem").to_str().unwrap(),
        ])
        .await
        .unwrap();
    store.git_text(&["config", "http.proxy", ""]).await.unwrap();
    std::fs::copy(
        dir.join("ca.pem"),
        store.root().join(crate::origin::TEST_CA),
    )
    .unwrap();
    assert!(store.confirm_origin(&url).await.is_err());
    (url, server)
}
