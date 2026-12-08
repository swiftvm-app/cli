//! The shared folders of a Windows machine, served over WebDAV, which Windows maps as a drive by
//! itself: QEMU on a Mac has no device to share folders through.
//!
//! The machine's process serves them while it runs, on this computer's loopback address, which
//! QEMU's network shows the guest as `10.0.2.2`. Other programs on this computer and other
//! machines can reach that address too, so the folders are under a path of the machine's own, a
//! secret that only its agent is told: whatever else asks is answered 404.
//!
//! Requests only reach what is in the folders. A path is taken apart into names, none of which
//! may be `.` or `..`, and the folder it ends in, once links are followed, has to be in the shared
//! folder. A guest changes the folders only through requests, which look at a path and act on it
//! while holding one lock, so that no other request can put a link in the way in between.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::store::Share;

/// The longest head of a request that is read.
const LONGEST_HEAD: usize = 64 * 1024;
/// The longest body that is read into memory: those of PROPFIND, PROPPATCH and LOCK, which are
/// small. PUT goes to a file.
const LONGEST_SMALL_BODY: u64 = 1 << 20;
/// How many connections are served at once. Windows opens a few.
const CONNECTIONS: usize = 64;
/// How long a connection may say nothing: a guest that stopped leaves its connections open.
const IDLE: Duration = Duration::from_secs(120);

/// A server of one machine's shared folders.
pub(crate) struct Server {
    inner: Arc<Inner>,
    port: u16,
}

struct Inner {
    /// The path that the folders are under: `/<secret>`.
    prefix: String,
    shares: Mutex<Vec<Share>>,
    /// Held while a request looks at the folders and acts on them.
    files: Mutex<()>,
    /// Where uploads are written before they are moved into place: a folder of this computer's
    /// that the guest can't reach.
    uploads: PathBuf,
    connections: AtomicUsize,
}

impl Server {
    /// Listens on this computer's loopback address, on a port that the system chooses, until the
    /// process ends. Uploads are written in `uploads` first, which is made empty.
    pub fn start(uploads: &Path) -> io::Result<Self> {
        _ = fs::remove_dir_all(uploads);
        fs::create_dir_all(uploads)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let secret = crate::random_hex(16).map_err(|error| io::Error::other(error.message))?;
        let inner = Arc::new(Inner {
            prefix: format!("/{secret}"),
            shares: Mutex::new(Vec::new()),
            files: Mutex::new(()),
            uploads: uploads.to_owned(),
            connections: AtomicUsize::new(0),
        });
        let serving = inner.clone();
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let Ok(connection) = connection else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                if serving.connections.fetch_add(1, Ordering::SeqCst) >= CONNECTIONS {
                    serving.connections.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let serving = serving.clone();
                std::thread::spawn(move || {
                    serving.serve(connection);
                    serving.connections.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Ok(Self { inner, port })
    }

    /// Serves these folders, and no others, from now on. Each is listed afresh whenever the
    /// guest looks.
    pub fn share(&self, shares: &[Share]) {
        *self.inner.shares.lock().unwrap() = shares.to_vec();
    }

    /// Where the guest finds the folders, which it reaches this computer at `host` for:
    /// `http://<host>:<port>/<secret>/`.
    pub fn location(&self, host: &str) -> String {
        format!("http://{host}:{}{}/", self.port, self.inner.prefix)
    }
}

/// A request, with its body if it is small.
struct Request {
    method: String,
    /// The path, decoded: what follows the secret.
    path: String,
    headers: HashMap<String, String>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

/// What a response carries.
enum Body {
    Empty,
    Bytes(Vec<u8>),
    /// `length` bytes of the file, from `start`.
    File {
        file: File,
        start: u64,
        length: u64,
    },
}

struct Response {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Body,
}

impl Response {
    fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Body::Empty,
        }
    }

    fn xml(status: u16, xml: String) -> Self {
        Self {
            status,
            headers: vec![("Content-Type", "application/xml; charset=utf-8".into())],
            body: Body::Bytes(xml.into_bytes()),
        }
    }
}

/// A request that fails, with the status that says why.
struct Failure(u16);

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Failure(match error.kind() {
            io::ErrorKind::NotFound => 404,
            io::ErrorKind::PermissionDenied
            | io::ErrorKind::ReadOnlyFilesystem
            | io::ErrorKind::Unsupported => 403,
            io::ErrorKind::AlreadyExists => 405,
            io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory => {
                409
            }
            io::ErrorKind::StorageFull => 507,
            _ => 500,
        })
    }
}

type Outcome = Result<Response, Failure>;

/// Where a path of the folders is.
enum Place {
    /// Above the folders, which it lists.
    Root,
    /// In the folder `share`, at `path` on this computer, which is `share.path` itself for the
    /// folder's own path.
    In { share: Share, path: PathBuf, top: bool },
}

impl Inner {
    fn serve(&self, connection: TcpStream) {
        _ = connection.set_read_timeout(Some(IDLE));
        _ = connection.set_write_timeout(Some(IDLE));
        _ = connection.set_nodelay(true);
        let Ok(writing) = connection.try_clone() else {
            return;
        };
        let mut reader = BufReader::with_capacity(64 * 1024, connection);
        let mut writer = io::BufWriter::with_capacity(64 * 1024, writing);
        loop {
            let request = match read_head(&mut reader) {
                Ok(Some(head)) => head,
                Ok(None) | Err(_) => return,
            };
            let (method, target, headers) = request;
            let has_body = headers.contains_key("transfer-encoding")
                || headers
                    .get("content-length")
                    .is_some_and(|length| length.trim() != "0");
            let inside = strip_target(&target)
                .and_then(|path| path.strip_prefix(&self.prefix))
                .filter(|path| path.is_empty() || path.starts_with('/'))
                .map(str::to_owned);
            let Some(path) = inside else {
                // Windows asks the server's root whether it speaks WebDAV before it looks any
                // further. The root says so, and holds nothing. Nothing is taken in outside the
                // secret: nobody else gets to fill this computer's disk. The connection ends after
                // one answer, so that whoever doesn't know the secret can't hold on to it.
                let response = if has_body {
                    Response::status(404)
                } else {
                    outside(&method, &target)
                };
                _ = send(&mut writer, &method, response, true);
                return;
            };
            let Some(path) = decode(&path) else {
                _ = send(&mut writer, &method, Response::status(400), true);
                return;
            };
            let request = Request {
                method,
                path,
                headers,
            };
            if request
                .header("expect")
                .is_some_and(|expect| expect.eq_ignore_ascii_case("100-continue"))
                && writer
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .and_then(|()| writer.flush())
                    .is_err()
            {
                return;
            }
            let chunked = request
                .header("transfer-encoding")
                .is_some_and(|encoding| encoding.to_ascii_lowercase().contains("chunked"));
            let length = request
                .header("content-length")
                .and_then(|length| length.trim().parse::<u64>().ok());
            let mut body = BodyReader::new(&mut reader, chunked, length.unwrap_or(0));
            let response = if request.method == "PUT" {
                self.put(&request, &mut body)
            } else {
                match body.read_small() {
                    Some(small) => self.handle(&request, &small),
                    None => Err(Failure(413)),
                }
            };
            // What the request didn't read of its body is read now, so that the next request
            // starts where it should.
            let finished = body.finish();
            let closes = !finished
                || request
                    .header("connection")
                    .is_some_and(|connection| connection.eq_ignore_ascii_case("close"));
            let response = response.unwrap_or_else(|Failure(status)| Response::status(status));
            if send(&mut writer, &request.method, response, closes).is_err() || closes {
                return;
            }
        }
    }

    fn handle(&self, request: &Request, body: &[u8]) -> Outcome {
        match request.method.as_str() {
            "OPTIONS" => Ok(options()),
            "PROPFIND" => self.propfind(request),
            "GET" | "HEAD" => self.get(request),
            "MKCOL" => self.make_folder(request, body),
            "DELETE" => self.delete(request),
            "MOVE" => self.transfer(request, true),
            "COPY" => self.transfer(request, false),
            // Windows sets a file's times and attributes so, and takes no for an error.
            "PROPPATCH" => self.refuse_in_read_only(request).map(|()| Response::xml(
                207,
                format!(
                    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>{}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>",
                    xml(&self.href(&request.path, false))
                ),
            )),
            // Windows locks a file before it writes it, but nothing else here writes the folders:
            // every lock is granted, and holds nothing. Not in a folder that nothing writes.
            "LOCK" => {
                self.refuse_in_read_only(request)?;
                let token = format!(
                    "opaquelocktoken:{}",
                    crate::random_hex(16).map_err(|_| Failure(500))?
                );
                let mut response = Response::xml(
                    200,
                    format!(
                        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth><D:timeout>Second-3600</D:timeout><D:locktoken><D:href>{token}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>"
                    ),
                );
                response.headers.push(("Lock-Token", format!("<{token}>")));
                Ok(response)
            }
            "UNLOCK" => Ok(Response::status(204)),
            _ => Ok(Response::status(405)),
        }
    }

    /// Fails with 403 for a request about something in a share that the guest may only read.
    fn refuse_in_read_only(&self, request: &Request) -> Result<(), Failure> {
        match self.place(&request.path) {
            Ok(Place::In { share, .. }) if share.read_only => Err(Failure(403)),
            _ => Ok(()),
        }
    }

    /// Where `path` is, which has to be in one of the folders, or above them.
    fn place(&self, path: &str) -> Result<Place, Failure> {
        let names: Vec<&str> = path.split('/').filter(|name| !name.is_empty()).collect();
        let Some((first, rest)) = names.split_first() else {
            return Ok(Place::Root);
        };
        if names
            .iter()
            .any(|name| matches!(*name, "." | "..") || name.contains(['\\', '\0']))
        {
            return Err(Failure(400));
        }
        let share = self
            .shares
            .lock()
            .unwrap()
            .iter()
            .find(|share| share.name == *first)
            .cloned()
            .ok_or(Failure(404))?;
        let root = share.path.canonicalize().map_err(|_| Failure(404))?;
        let mut path = root.clone();
        path.extend(rest);
        // The folder that it is in, links followed, is in the shared folder. A link that it is
        // itself is followed only where it is read: see `readable`.
        if let Some(parent) = path.parent().filter(|_| !rest.is_empty()) {
            match parent.canonicalize() {
                Ok(real) if real.starts_with(&root) => {}
                Ok(_) => return Err(Failure(403)),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Place::In {
            share,
            path,
            top: rest.is_empty(),
        })
    }

    /// The path of `place`, for reading: a link in the folder may point elsewhere in it, and
    /// nowhere else.
    fn readable(&self, place: &Place) -> Result<PathBuf, Failure> {
        let Place::In { share, path, .. } = place else {
            return Err(Failure(405));
        };
        let real = path.canonicalize()?;
        let root = share.path.canonicalize()?;
        if !real.starts_with(&root) {
            return Err(Failure(403));
        }
        Ok(path.clone())
    }

    /// The path of `place`, for changing it: in a folder that may be changed, and not the shared
    /// folder itself.
    fn writable(&self, place: &Place) -> Result<PathBuf, Failure> {
        match place {
            Place::Root => Err(Failure(403)),
            Place::In { top: true, .. } => Err(Failure(403)),
            Place::In { share, .. } if share.read_only => Err(Failure(403)),
            Place::In { path, .. } => Ok(path.clone()),
        }
    }

    /// The href of `path`, a path under the secret, encoded.
    fn href(&self, path: &str, folder: bool) -> String {
        let mut href = self.prefix.clone();
        for name in path.split('/').filter(|name| !name.is_empty()) {
            href.push('/');
            href.push_str(&encode(name));
        }
        if folder || href == self.prefix {
            href.push('/');
        }
        href
    }

    fn propfind(&self, request: &Request) -> Outcome {
        let _files = self.files.lock().unwrap();
        let depth_zero = request.header("depth").is_some_and(|depth| depth.trim() == "0");
        let place = self.place(&request.path)?;
        let mut entries = Vec::new();
        match &place {
            Place::Root => {
                entries.push(folder_entry(self.href("", true), None));
                if !depth_zero {
                    let shares = self.shares.lock().unwrap().clone();
                    for share in shares {
                        let metadata = fs::metadata(&share.path).ok();
                        entries.push(folder_entry(self.href(&share.name, true), metadata.as_ref()));
                    }
                }
            }
            Place::In { .. } => {
                let path = self.readable(&place)?;
                let metadata = fs::metadata(&path)?;
                let base = request.path.trim_end_matches('/').to_string();
                let read_only = matches!(&place, Place::In { share, .. } if share.read_only);
                entries.push(entry(&self.href(&base, metadata.is_dir()), &metadata, read_only));
                if metadata.is_dir() && !depth_zero {
                    let root = match &place {
                        Place::In { share, .. } => share.path.canonicalize()?,
                        Place::Root => unreachable!(),
                    };
                    for child in fs::read_dir(&path)?.flatten() {
                        let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                            continue;
                        };
                        // A link out of the folder isn't listed.
                        let Ok(real) = child.path().canonicalize() else {
                            continue;
                        };
                        if !real.starts_with(&root) {
                            continue;
                        }
                        let Ok(metadata) = fs::metadata(child.path()) else {
                            continue;
                        };
                        let href = self.href(&format!("{base}/{name}"), metadata.is_dir());
                        entries.push(entry(&href, &metadata, read_only));
                    }
                }
            }
        }
        let mut body =
            String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">");
        for entry in entries {
            body.push_str(&entry);
        }
        body.push_str("</D:multistatus>");
        Ok(Response::xml(207, body))
    }

    fn get(&self, request: &Request) -> Outcome {
        let (file, size) = {
            let _files = self.files.lock().unwrap();
            let place = self.place(&request.path)?;
            if matches!(place, Place::Root) {
                return Ok(Response::status(200));
            }
            let path = self.readable(&place)?;
            let metadata = fs::metadata(&path)?;
            if metadata.is_dir() {
                return Ok(Response::status(200));
            }
            // Only a file is read. Opening anything else, as a pipe, could wait for ever, and every
            // other request with it: it isn't opened, and isn't waited for if it took the file's
            // place meanwhile.
            if !metadata.is_file() {
                return Err(Failure(403));
            }
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() {
                return Err(Failure(403));
            }
            (file, metadata.len())
        };
        let mut response = Response {
            status: 200,
            headers: vec![
                ("Accept-Ranges", "bytes".into()),
                ("Content-Type", "application/octet-stream".into()),
            ],
            body: Body::File {
                file,
                start: 0,
                length: size,
            },
        };
        if let Some(range) = request.header("range") {
            match byte_range(range, size) {
                Some((start, end)) => {
                    response.status = 206;
                    response
                        .headers
                        .push(("Content-Range", format!("bytes {start}-{end}/{size}")));
                    if let Body::File {
                        start: from, length, ..
                    } = &mut response.body
                    {
                        *from = start;
                        *length = end - start + 1;
                    }
                }
                None if size > 0 => {
                    let mut refused = Response::status(416);
                    refused.headers.push(("Content-Range", format!("bytes */{size}")));
                    return Ok(refused);
                }
                None => {}
            }
        }
        Ok(response)
    }

    fn put(&self, request: &Request, body: &mut BodyReader<'_>) -> Outcome {
        // Said before the upload is read, which may be large.
        {
            let _files = self.files.lock().unwrap();
            let place = self.place(&request.path).map_err(missing_parent)?;
            let path = self.writable(&place)?;
            if path.is_dir() {
                return Err(Failure(405));
            }
        }
        static UPLOADS: AtomicU64 = AtomicU64::new(0);
        let upload = self
            .uploads
            .join(format!("upload-{}", UPLOADS.fetch_add(1, Ordering::SeqCst)));
        let written = File::create(&upload).and_then(|mut file| {
            io::copy(body, &mut file)?;
            file.flush()
        });
        let result = written.map_err(Failure::from).and_then(|()| {
            if !body.complete() {
                return Err(Failure(400));
            }
            // Looked at again: the guest may have changed the folders while it uploaded.
            let _files = self.files.lock().unwrap();
            let place = self.place(&request.path)?;
            let path = self.writable(&place)?;
            if path.is_dir() {
                return Err(Failure(405));
            }
            let existed = fs::symlink_metadata(&path).is_ok();
            move_or_copy(&upload, &path)?;
            Ok(Response::status(if existed { 204 } else { 201 }))
        });
        _ = fs::remove_file(&upload);
        result
    }

    fn make_folder(&self, request: &Request, body: &[u8]) -> Outcome {
        let _files = self.files.lock().unwrap();
        let place = self.place(&request.path).map_err(missing_parent)?;
        let path = self.writable(&place)?;
        if !body.is_empty() {
            return Err(Failure(415));
        }
        if fs::symlink_metadata(&path).is_ok() {
            return Err(Failure(405));
        }
        match fs::create_dir(&path) {
            Ok(()) => Ok(Response::status(201)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(Failure(409)),
            Err(error) => Err(error.into()),
        }
    }

    fn delete(&self, request: &Request) -> Outcome {
        let _files = self.files.lock().unwrap();
        let place = self.place(&request.path)?;
        let path = self.writable(&place)?;
        remove(&path)?;
        Ok(Response::status(204))
    }

    fn transfer(&self, request: &Request, moving: bool) -> Outcome {
        let destination = request
            .header("destination")
            .and_then(strip_target)
            .and_then(|target| target.strip_prefix(&self.prefix).map(str::to_owned))
            .and_then(|path| decode(&path))
            .ok_or(Failure(400))?;
        let overwrite = !request
            .header("overwrite")
            .is_some_and(|overwrite| overwrite.trim().eq_ignore_ascii_case("F"));
        let _files = self.files.lock().unwrap();
        let source_place = self.place(&request.path)?;
        let source = if moving {
            self.writable(&source_place)?
        } else {
            self.readable(&source_place)?
        };
        let entry = fs::symlink_metadata(&source)?;
        // What a copy copies is what a link points to.
        let copied = if moving {
            entry.clone()
        } else {
            fs::metadata(&source)?
        };
        let target_place = self.place(&destination)?;
        let target = self.writable(&target_place)?;
        if target == source || same_path(&target, &source) {
            return Err(Failure(403));
        }
        if !target.parent().is_some_and(Path::is_dir) {
            return Err(Failure(409));
        }
        let existing = fs::symlink_metadata(&target).ok();
        // Not into itself, nor onto a folder that it is in, links followed.
        if target.parent().is_some_and(|folder| is_in(folder, &copied))
            || existing
                .as_ref()
                .is_some_and(|existing| source.parent().is_some_and(|folder| is_in(folder, existing)))
        {
            return Err(Failure(409));
        }
        // On a file system that ignores case, a name that differs from the source's in case alone
        // is the source's own: a move renames it, and a copy would be of it onto itself.
        if existing
            .as_ref()
            .is_some_and(|existing| same_entry(&source, &entry, &target, existing))
        {
            if !moving {
                return Err(Failure(403));
            }
            fs::rename(&source, &target)?;
            // Unless they are two links of one file, which a rename leaves as they are.
            if !held(&source) {
                return Ok(Response::status(201));
            }
        }
        let existed = existing.is_some();
        if existed {
            if !overwrite {
                return Err(Failure(412));
            }
            replace(&source, &target, moving)?;
        } else if moving {
            move_or_copy(&source, &target)?;
        } else {
            copy_into_place(&source, &target, false)?;
        }
        Ok(Response::status(if existed { 204 } else { 201 }))
    }
}

/// What the server says it can do.
fn options() -> Response {
    Response {
        status: 200,
        headers: vec![
            ("DAV", "1, 2".into()),
            ("MS-Author-Via", "DAV".into()),
            (
                "Allow",
                "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, MOVE, COPY, PROPFIND, PROPPATCH, LOCK, UNLOCK"
                    .into(),
            ),
        ],
        body: Body::Empty,
    }
}

/// The answer to a request without a body outside the secret: the root is an empty folder, and
/// there is nothing else.
fn outside(method: &str, target: &str) -> Response {
    let root = strip_target(target) == Some("/");
    match method {
        "OPTIONS" => options(),
        "PROPFIND" if root => Response::xml(
            207,
            format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">{}</D:multistatus>",
                folder_entry("/".into(), None)
            ),
        ),
        _ => Response::status(404),
    }
}

/// What WebDAV answers to something made in a folder that isn't there: a conflict.
fn missing_parent(failure: Failure) -> Failure {
    Failure(if failure.0 == 404 { 409 } else { failure.0 })
}

/// Moves what is at `from` to `to`, by copying it where they are on two file systems.
fn move_or_copy(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
            copy_into_place(from, to, true)?;
            remove(from)
        }
        Err(error) => Err(error),
    }
}

/// Moves or copies what is at `from` in place of what is at `to`. That is put aside first, and
/// removed once something has taken its place, or put back if nothing has: a move or a copy that
/// fails loses nothing.
fn replace(from: &Path, to: &Path, moving: bool) -> io::Result<()> {
    let aside = beside(to, "replaced")?;
    fs::rename(to, &aside)?;
    let placed = if moving {
        move_or_copy(from, to)
    } else {
        copy_into_place(from, to, false)
    };
    if fs::symlink_metadata(to).is_ok() {
        _ = remove(&aside);
    } else {
        _ = fs::rename(&aside, to);
    }
    placed
}

/// A new name next to `to`, for what is there for a moment.
fn beside(to: &Path, what: &str) -> io::Result<PathBuf> {
    static NAMES: AtomicU64 = AtomicU64::new(0);
    let folder = to.parent().ok_or(io::ErrorKind::InvalidInput)?;
    Ok(folder.join(format!(
        ".{}-{what}-{}-{}",
        proto::NAME,
        std::process::id(),
        NAMES.fetch_add(1, Ordering::SeqCst)
    )))
}

/// Copies `from` to a new name next to `to`, then renames it `to`: a link that is at `to` is
/// replaced, and not followed out of the folder. With `moving`, as a move between two file
/// systems does it: see `copy_tree`.
fn copy_into_place(from: &Path, to: &Path, moving: bool) -> io::Result<()> {
    let partial = beside(to, "copy")?;
    let copied = copy_tree(from, &partial, moving).and_then(|()| fs::rename(&partial, to));
    if copied.is_err() {
        _ = remove(&partial);
    }
    copied
}

/// Copies a file, or a folder with what is in it. A copy of a link is one of what it points to,
/// which `readable` has seen is in the folder. Links in a folder aren't followed: they could
/// point out of the folder. A copy leaves them out, and a move makes them again, as they are, for
/// a link is followed only where it is read. Neither copies a pipe or a device: a copy leaves
/// those in a folder out, and a move refuses them, before anything is removed.
fn copy_tree(from: &Path, to: &Path, moving: bool) -> io::Result<()> {
    let metadata = if moving {
        fs::symlink_metadata(from)?
    } else {
        fs::metadata(from)?
    };
    copy_entry(from, to, &metadata, moving)
}

fn copy_entry(from: &Path, to: &Path, metadata: &fs::Metadata, moving: bool) -> io::Result<()> {
    if metadata.is_dir() {
        fs::create_dir(to)?;
        for child in fs::read_dir(from)? {
            let child = child?;
            let path = child.path();
            let metadata = fs::symlink_metadata(&path)?;
            if !moving && !metadata.is_dir() && !metadata.is_file() {
                continue;
            }
            copy_entry(&path, &to.join(child.file_name()), &metadata, moving)?;
        }
        Ok(())
    } else if metadata.is_file() {
        fs::copy(from, to).map(drop)
    } else if metadata.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)
    } else {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Whether `path`, or a folder that it is in, links followed, is the file of `metadata`. The path
/// is resolved first: a link's own folders aren't those of what it points to.
fn is_in(path: &Path, metadata: &fs::Metadata) -> bool {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    resolved
        .ancestors()
        .chain(path.ancestors())
        .any(|folder| fs::metadata(folder).is_ok_and(|folder| same_file(&folder, metadata)))
}

fn same_file(one: &fs::Metadata, other: &fs::Metadata) -> bool {
    one.dev() == other.dev() && one.ino() == other.ino()
}

/// Whether `one` and `other` are one name in one folder, links followed.
fn same_path(one: &Path, other: &Path) -> bool {
    one.file_name() == other.file_name()
        && one.parent().zip(other.parent()).is_some_and(|(one, other)| {
            fs::metadata(one).is_ok_and(|one| fs::metadata(other).is_ok_and(|other| same_file(&one, &other)))
        })
}

/// Whether `from` and `to` are one entry by two names, as on a file system that ignores case: the
/// same file, under a name that its folder doesn't hold as it is. Two links of one file are two
/// entries, each in its folder by its own name.
fn same_entry(from: &Path, of: &fs::Metadata, to: &Path, metadata: &fs::Metadata) -> bool {
    same_file(of, metadata) && !(held(from) && held(to))
}

/// Whether the folder of `path` holds its name as it is.
fn held(path: &Path) -> bool {
    path.parent().zip(path.file_name()).is_some_and(|(folder, name)| {
        fs::read_dir(folder)
            .is_ok_and(|mut entries| entries.any(|entry| entry.is_ok_and(|entry| entry.file_name() == name)))
    })
}

/// Removes a file, a link or a folder with what is in it. A link is removed, not followed.
fn remove(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// A folder's entry, of what may not be on this computer: the list of the folders itself.
fn folder_entry(href: String, metadata: Option<&fs::Metadata>) -> String {
    let modified = metadata.and_then(|metadata| metadata.modified().ok());
    properties(&href, true, 0, modified, false)
}

fn entry(href: &str, metadata: &fs::Metadata, read_only: bool) -> String {
    properties(
        href,
        metadata.is_dir(),
        metadata.len(),
        metadata.modified().ok(),
        read_only,
    )
}

/// `read_only` marks a file with the attribute that Windows' client reads, so that it refuses to
/// open the file for writing or to delete it itself, instead of keeping the change in its cache
/// as if the server had taken it, and answering a refusal at the end with nothing.
fn properties(href: &str, folder: bool, size: u64, modified: Option<SystemTime>, read_only: bool) -> String {
    let seconds = modified
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs());
    let name = href
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .map(|name| decode(name).unwrap_or_default())
        .unwrap_or_default();
    // XML can't hold every name that a file may have, which isn't shown then: the href, which is
    // encoded, still says it.
    let name = if xml_can_hold(&name) {
        format!("<D:displayname>{}</D:displayname>", xml(&name))
    } else {
        String::new()
    };
    let kind = if folder {
        "<D:resourcetype><D:collection/></D:resourcetype>".to_string()
    } else {
        format!(
            "<D:resourcetype/><D:getcontentlength>{size}</D:getcontentlength><D:getcontenttype>application/octet-stream</D:getcontenttype><D:getetag>\"{size:x}-{seconds:x}\"</D:getetag>"
        )
    };
    let attributes = if read_only && !folder {
        "<W:Win32FileAttributes xmlns:W=\"urn:schemas-microsoft-com:\">00000001</W:Win32FileAttributes>"
    } else {
        ""
    };
    format!(
        "<D:response><D:href>{}</D:href><D:propstat><D:prop>{name}{kind}<D:creationdate>{}</D:creationdate><D:getlastmodified>{}</D:getlastmodified>{attributes}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        xml(href),
        iso_date(seconds),
        http_date(seconds),
    )
}

/// A request's method, target and headers.
type Head = (String, String, HashMap<String, String>);

/// The method, target and headers of the next request, whose names are in lower case. `None`
/// once the other side has hung up.
fn read_head(reader: &mut impl BufRead) -> io::Result<Option<Head>> {
    let mut head = Vec::new();
    loop {
        let before = head.len();
        let read = reader
            .by_ref()
            .take((LONGEST_HEAD - before) as u64 + 1)
            .read_until(b'\n', &mut head)?;
        if read == 0 {
            return if head.is_empty() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        if head.len() > LONGEST_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // Empty lines before a request are let be.
        if head == b"\r\n" || head == b"\n" {
            head.clear();
            continue;
        }
        if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
            break;
        }
    }
    let text = String::from_utf8(head).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let (Some(method), Some(target)) = (first.next(), first.next()) else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    Ok(Some((method.to_ascii_uppercase(), target.to_string(), headers)))
}

/// The path of a request's target, or a Destination header, without its scheme, host and query.
fn strip_target(target: &str) -> Option<&str> {
    let path = match target.find("://") {
        Some(scheme) => {
            let rest = &target[scheme + 3..];
            &rest[rest.find('/')?..]
        }
        None => target,
    };
    let path = path.split(['?', '#']).next()?;
    path.starts_with('/').then_some(path)
}

/// The body of a request, as it arrives: of a length, or in chunks.
struct BodyReader<'a> {
    reader: &'a mut dyn BufRead,
    chunked: bool,
    /// What is left of the body, or of the chunk.
    left: u64,
    /// The last chunk has been read, or the whole body.
    done: bool,
    failed: bool,
}

impl<'a> BodyReader<'a> {
    fn new(reader: &'a mut dyn BufRead, chunked: bool, length: u64) -> Self {
        Self {
            reader,
            chunked,
            left: if chunked { 0 } else { length },
            done: !chunked && length == 0,
            failed: false,
        }
    }

    /// The whole body, if it is small.
    fn read_small(&mut self) -> Option<Vec<u8>> {
        let mut body = Vec::new();
        self.by_ref()
            .take(LONGEST_SMALL_BODY + 1)
            .read_to_end(&mut body)
            .ok()?;
        (body.len() as u64 <= LONGEST_SMALL_BODY).then_some(body)
    }

    /// Whether the body arrived whole.
    fn complete(&self) -> bool {
        self.done && !self.failed
    }

    /// Reads what is left of the body. Whether the connection can go on to the next request.
    fn finish(&mut self) -> bool {
        if !self.done && !self.failed {
            _ = io::copy(&mut self.by_ref().take(1 << 40), &mut io::sink());
        }
        self.complete()
    }

    fn line(&mut self) -> io::Result<String> {
        let mut line = Vec::new();
        (&mut *self.reader).take(4096).read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        String::from_utf8(line).map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

impl Read for BodyReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.done || self.failed || buffer.is_empty() {
            return Ok(0);
        }
        if self.chunked && self.left == 0 {
            let size = self.line().and_then(|line| {
                let size = line.split(';').next().unwrap_or_default().trim();
                u64::from_str_radix(size, 16).map_err(|_| io::ErrorKind::InvalidData.into())
            });
            let size = size.inspect_err(|_| self.failed = true)?;
            if size == 0 {
                // Trailers, then an empty line.
                loop {
                    let line = self.line().inspect_err(|_| self.failed = true)?;
                    if line.trim().is_empty() {
                        break;
                    }
                }
                self.done = true;
                return Ok(0);
            }
            self.left = size;
        }
        let wanted = buffer.len().min(self.left.min(usize::MAX as u64) as usize);
        let count = self
            .reader
            .read(&mut buffer[..wanted])
            .inspect_err(|_| self.failed = true)?;
        if count == 0 {
            self.failed = true;
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= count as u64;
        if self.left == 0 {
            if self.chunked {
                // The line break after the chunk.
                let end = self.line().inspect_err(|_| self.failed = true)?;
                if !end.trim().is_empty() {
                    self.failed = true;
                    return Err(io::ErrorKind::InvalidData.into());
                }
            } else {
                self.done = true;
            }
        }
        Ok(count)
    }
}

/// Writes `response` to a request of `method`. With `closes`, says that the connection ends.
fn send(writer: &mut impl Write, method: &str, response: Response, closes: bool) -> io::Result<()> {
    let length = match &response.body {
        Body::Empty => 0,
        Body::Bytes(bytes) => bytes.len() as u64,
        Body::File { length, .. } => *length,
    };
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, reason(response.status));
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {length}\r\nConnection: {}\r\n\r\n",
        if closes { "close" } else { "keep-alive" }
    ));
    writer.write_all(head.as_bytes())?;
    if method != "HEAD" {
        match response.body {
            Body::Empty => {}
            Body::Bytes(bytes) => writer.write_all(&bytes)?,
            Body::File {
                mut file,
                start,
                length,
            } => {
                file.seek(SeekFrom::Start(start))?;
                let copied = io::copy(&mut file.take(length), writer)?;
                // A file that got shorter meanwhile can't keep the promise: the connection ends.
                if copied != length {
                    writer.flush()?;
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
        }
    }
    writer.flush()
}

fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        507 => "Insufficient Storage",
        _ => "Internal Server Error",
    }
}

/// The first and last byte that a `Range` header asks for, of a file of `size` bytes. Only one
/// range is served, which is all that Windows asks for.
fn byte_range(header: &str, size: u64) -> Option<(u64, u64)> {
    let (first, last) = header
        .trim()
        .strip_prefix("bytes=")?
        .split(',')
        .next()?
        .split_once('-')?;
    let (first, last) = (first.trim(), last.trim());
    if size == 0 {
        return None;
    }
    let (start, end) = if first.is_empty() {
        // The last bytes.
        let count: u64 = last.parse().ok()?;
        (size.saturating_sub(count.min(size)), size - 1)
    } else {
        let start: u64 = first.parse().ok()?;
        let end = if last.is_empty() {
            size - 1
        } else {
            last.parse::<u64>().ok()?.min(size - 1)
        };
        (start, end)
    };
    (start <= end && start < size).then_some((start, end))
}

/// `text`, percent-decoded, if it is UTF-8.
fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// A name, percent-encoded for a path.
fn encode(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Whether XML can hold `text`, which it can't with most control characters.
fn xml_can_hold(text: &str) -> bool {
    text.chars()
        .all(|character| matches!(character, '\t' | '\n' | '\r' | ' '..='\u{FFFD}' | '\u{10000}'..))
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The year, month, day, hour, minute and second of `seconds` since 1970, in UTC.
fn civil(seconds: u64) -> (i64, u32, u32, u64, u64, u64) {
    let days = (seconds / 86400) as i64;
    let time = seconds % 86400;
    // Howard Hinnant's days_from_civil, the other way round.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day, time / 3600, time / 60 % 60, time % 60)
}

/// `Thu, 01 Jan 1970 00:00:00 GMT`.
fn http_date(seconds: u64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (year, month, day, hour, minute, second) = civil(seconds);
    format!(
        "{}, {day:02} {} {year} {hour:02}:{minute:02}:{second:02} GMT",
        DAYS[(seconds / 86400 % 7) as usize],
        MONTHS[month as usize - 1]
    )
}

/// `1970-01-01T00:00:00Z`.
fn iso_date(seconds: u64) -> String {
    let (year, month, day, hour, minute, second) = civil(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Shutdown;

    struct Fixture {
        root: PathBuf,
        server: Server,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.root);
        }
    }

    fn fixture(test: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("webdav-{test}-{}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        for folder in ["writable/sub", "readonly", "outside", "uploads"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join("writable/hello.txt"), b"hello, world").unwrap();
        fs::write(root.join("readonly/kept.txt"), b"kept").unwrap();
        fs::write(root.join("outside/secret.txt"), b"secret").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join("writable/escape")).unwrap();
        std::os::unix::fs::symlink(root.join("writable/hello.txt"), root.join("writable/inside")).unwrap();
        let server = Server::start(&root.join("uploads")).unwrap();
        server.share(&[
            Share {
                name: "My Files".into(),
                path: root.join("writable"),
                read_only: false,
            },
            Share {
                name: "ro".into(),
                path: root.join("readonly"),
                read_only: true,
            },
        ]);
        Fixture { root, server }
    }

    impl Fixture {
        fn prefix(&self) -> String {
            self.server.inner.prefix.clone()
        }

        /// Sends `request` raw, and returns the status, the headers and the body of the answer.
        fn ask(&self, request: &[u8]) -> (u16, String, Vec<u8>) {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.server.port)).unwrap();
            stream.write_all(request).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let head_request = request.starts_with(b"HEAD ");
            let (status, head, body) = read_response(&mut reader, head_request);
            _ = stream.shutdown(Shutdown::Both);
            (status, head, body)
        }

        fn request(&self, method: &str, path: &str, headers: &str, body: &[u8]) -> (u16, String, Vec<u8>) {
            let mut request = format!(
                "{method} {}{path} HTTP/1.1\r\nHost: 10.0.2.2\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                self.prefix(),
                body.len()
            )
            .into_bytes();
            request.extend_from_slice(body);
            self.ask(&request)
        }
    }

    /// The answer to a request, whose body isn't there for `HEAD`.
    fn read_response(reader: &mut impl BufRead, head_request: bool) -> (u16, String, Vec<u8>) {
        let mut head = String::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        let status = head[9..12].parse().unwrap();
        if status == 100 || head_request {
            return (status, head, Vec::new());
        }
        let length: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length: "))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        (status, head, body)
    }

    #[test]
    fn only_the_secret_path_is_served() {
        let fixture = fixture("secret");
        // The root speaks WebDAV, for Windows to ask, and lists nothing.
        let (status, head, _) = fixture.ask(b"OPTIONS / HTTP/1.1\r\n\r\n");
        assert!(status == 200 && head.contains("DAV: 1, 2"));
        let (status, _, body) = fixture.ask(b"PROPFIND / HTTP/1.1\r\nDepth: 1\r\n\r\n");
        assert_eq!(status, 207);
        let body = String::from_utf8(body).unwrap();
        assert_eq!(body.matches("<D:response>").count(), 1, "{body}");
        assert!(!body.contains("My%20Files") && !body.contains(&fixture.prefix()));
        let (status, ..) = fixture.ask(b"GET /0000/My%20Files/hello.txt HTTP/1.1\r\n\r\n");
        assert_eq!(status, 404);
        let (status, ..) = fixture.ask(b"PROPFIND /My%20Files/ HTTP/1.1\r\nDepth: 1\r\n\r\n");
        assert_eq!(status, 404);
        // Nothing is written outside it, and every connection ends after one answer.
        let (status, head, _) = fixture.ask(b"PUT /new.txt HTTP/1.1\r\nContent-Length: 1\r\n\r\nx");
        assert!(status == 404 && head.contains("Connection: close"));
        let (_, head, _) = fixture.ask(b"OPTIONS / HTTP/1.1\r\n\r\n");
        assert!(head.contains("Connection: close"));
        // A path that only starts like the secret isn't under it.
        let (status, ..) = fixture.ask(format!("GET {}0/x HTTP/1.1\r\n\r\n", fixture.prefix()).as_bytes());
        assert_eq!(status, 404);
        assert!(
            fixture
                .server
                .location("10.0.2.2")
                .starts_with("http://10.0.2.2:")
        );
        assert!(
            fixture
                .server
                .location("10.0.2.2")
                .ends_with(&format!("{}/", fixture.prefix()))
        );
    }

    #[test]
    fn folders_are_listed_with_their_files() {
        let fixture = fixture("list");
        let (status, _, body) = fixture.request("PROPFIND", "/", "Depth: 1\r\n", b"");
        assert_eq!(status, 207);
        let body = String::from_utf8(body).unwrap();
        assert!(
            body.contains(&format!("<D:href>{}/My%20Files/</D:href>", fixture.prefix())),
            "{body}"
        );
        assert!(body.contains(&format!("<D:href>{}/ro/</D:href>", fixture.prefix())));

        let (status, _, body) = fixture.request("PROPFIND", "/My%20Files/", "Depth: 1\r\n", b"");
        assert_eq!(status, 207);
        let body = String::from_utf8(body).unwrap();
        assert!(
            body.contains("hello.txt</D:href>")
                && body.contains("<D:getcontentlength>12</D:getcontentlength>")
        );
        assert!(body.contains("/My%20Files/sub/</D:href>"));
        // A link inside is listed, and one out of the folder isn't.
        assert!(body.contains("/inside</D:href>"));
        assert!(!body.contains("escape"), "{body}");

        let (status, _, body) = fixture.request("PROPFIND", "/My%20Files/hello.txt", "Depth: 0\r\n", b"");
        assert_eq!(status, 207);
        assert_eq!(
            String::from_utf8(body).unwrap().matches("<D:response>").count(),
            1
        );
        let (status, ..) = fixture.request("PROPFIND", "/My%20Files/missing", "Depth: 0\r\n", b"");
        assert_eq!(status, 404);
    }

    #[test]
    fn files_are_read_whole_or_in_part() {
        let fixture = fixture("read");
        let (status, _, body) = fixture.request("GET", "/My%20Files/hello.txt", "", b"");
        assert_eq!((status, body.as_slice()), (200, &b"hello, world"[..]));
        let (status, head, body) =
            fixture.request("GET", "/My%20Files/hello.txt", "Range: bytes=7-\r\n", b"");
        assert_eq!((status, body.as_slice()), (206, &b"world"[..]));
        assert!(head.contains("Content-Range: bytes 7-11/12"));
        let (status, _, body) = fixture.request("GET", "/My%20Files/hello.txt", "Range: bytes=-5\r\n", b"");
        assert_eq!((status, body.as_slice()), (206, &b"world"[..]));
        let (status, ..) = fixture.request("GET", "/My%20Files/hello.txt", "Range: bytes=50-60\r\n", b"");
        assert_eq!(status, 416);
        let (status, head, body) = fixture.request("HEAD", "/My%20Files/hello.txt", "", b"");
        assert!(status == 200 && body.is_empty() && head.contains("Content-Length: 12"));
    }

    #[test]
    fn nothing_outside_the_folders_is_reached() {
        let fixture = fixture("escape");
        for path in [
            "/My%20Files/escape/secret.txt",
            "/My%20Files/../outside/secret.txt",
            "/My%20Files/%2e%2e/outside/secret.txt",
            "/My%20Files/escape",
        ] {
            let (status, _, body) = fixture.request("GET", path, "", b"");
            assert!(matches!(status, 400 | 403), "{path}: {status}");
            assert!(body.is_empty());
        }
        // Written through a link out of the folder: refused, and nothing is written there.
        let (status, ..) = fixture.request("PUT", "/My%20Files/escape/new.txt", "", b"x");
        assert_eq!(status, 403);
        assert!(!fixture.root.join("outside/new.txt").exists());
        // Moved out through one.
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/hello.txt",
            &format!(
                "Destination: http://10.0.2.2{}/My%20Files/escape/moved.txt\r\n",
                fixture.prefix()
            ),
            b"",
        );
        assert_eq!(status, 403);
        // A link that points inside is read.
        let (status, _, body) = fixture.request("GET", "/My%20Files/inside", "", b"");
        assert_eq!((status, body.as_slice()), (200, &b"hello, world"[..]));
        // Deleting a link out of the folder removes the link alone.
        let (status, ..) = fixture.request("DELETE", "/My%20Files/escape", "", b"");
        assert_eq!(status, 204);
        assert!(fixture.root.join("outside/secret.txt").exists());
    }

    #[test]
    fn files_and_folders_are_written_moved_copied_and_deleted() {
        let fixture = fixture("write");
        let (status, ..) = fixture.request("PUT", "/My%20Files/sub/new%20file.txt", "", b"new");
        assert_eq!(status, 201);
        assert_eq!(
            fs::read(fixture.root.join("writable/sub/new file.txt")).unwrap(),
            b"new"
        );
        let (status, ..) = fixture.request("PUT", "/My%20Files/sub/new%20file.txt", "", b"newer");
        assert_eq!(status, 204);
        assert_eq!(
            fs::read(fixture.root.join("writable/sub/new file.txt")).unwrap(),
            b"newer"
        );
        let (status, ..) = fixture.request("PUT", "/My%20Files/missing/file.txt", "", b"x");
        assert_eq!(status, 409);

        let (status, ..) = fixture.request("MKCOL", "/My%20Files/made", "", b"");
        assert_eq!(status, 201);
        let (status, ..) = fixture.request("MKCOL", "/My%20Files/made", "", b"");
        assert_eq!(status, 405);

        let destination = |path: &str| format!("Destination: {}{path}\r\n", fixture.prefix());
        let (status, ..) = fixture.request(
            "COPY",
            "/My%20Files/sub",
            &destination("/My%20Files/made/copy"),
            b"",
        );
        assert_eq!(status, 201);
        assert_eq!(
            fs::read(fixture.root.join("writable/made/copy/new file.txt")).unwrap(),
            b"newer"
        );
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/hello.txt",
            &format!(
                "{}Overwrite: F\r\n",
                destination("/My%20Files/made/copy/new%20file.txt")
            ),
            b"",
        );
        assert_eq!(status, 412);
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/hello.txt",
            &destination("/My%20Files/made/hi.txt"),
            b"",
        );
        assert_eq!(status, 201);
        assert!(!fixture.root.join("writable/hello.txt").exists());
        assert!(fixture.root.join("writable/made/hi.txt").exists());
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/made",
            &destination("/My%20Files/made/inner"),
            b"",
        );
        assert_eq!(status, 409);

        let (status, ..) = fixture.request("DELETE", "/My%20Files/made", "", b"");
        assert_eq!(status, 204);
        assert!(!fixture.root.join("writable/made").exists());
        // The folder itself stays.
        let (status, ..) = fixture.request("DELETE", "/My%20Files/", "", b"");
        assert_eq!(status, 403);
        assert!(fixture.root.join("writable").is_dir());
    }

    #[test]
    fn read_only_folders_refuse_changes() {
        let fixture = fixture("readonly");
        let into = |name: &str| format!("Destination: {}/ro/{name}\r\n", fixture.prefix());
        let out = format!("Destination: {}/My%20Files/moved.txt\r\n", fixture.prefix());
        let copied = into("copied.txt");
        let renamed = into("renamed.txt");
        for (method, path, headers) in [
            ("PUT", "/ro/new.txt", ""),
            ("PUT", "/ro/kept.txt", ""),
            ("MKCOL", "/ro/folder", ""),
            ("DELETE", "/ro/kept.txt", ""),
            ("DELETE", "/ro", ""),
            ("COPY", "/My%20Files/hello.txt", copied.as_str()),
            // A move takes the source away: out of the folder is a change of it too.
            ("MOVE", "/ro/kept.txt", out.as_str()),
            ("MOVE", "/ro/kept.txt", renamed.as_str()),
            ("MOVE", "/My%20Files/hello.txt", renamed.as_str()),
            ("PROPPATCH", "/ro/kept.txt", ""),
            ("LOCK", "/ro/kept.txt", ""),
        ] {
            let (status, ..) = fixture.request(method, path, headers, b"x");
            assert_eq!(status, 403, "{method} {path}");
        }
        assert_eq!(fs::read_dir(fixture.root.join("readonly")).unwrap().count(), 1);
        assert!(fixture.root.join("writable/hello.txt").is_file());
        assert!(!fixture.root.join("writable/moved.txt").exists());
        // Reading it, and copying out of it, are what it is for.
        let (status, _, body) = fixture.request("GET", "/ro/kept.txt", "", b"");
        assert_eq!((status, body.as_slice()), (200, &b"kept"[..]));
        // Windows' client is told that its files are read-only, so that it refuses changes itself.
        let (status, _, body) = fixture.request("PROPFIND", "/ro/", "Depth: 1\r\n", b"");
        assert_eq!(status, 207);
        assert!(String::from_utf8_lossy(&body).contains("Win32FileAttributes"));
        let (_, _, body) = fixture.request("PROPFIND", "/My%20Files/", "Depth: 1\r\n", b"");
        assert!(!String::from_utf8_lossy(&body).contains("Win32FileAttributes"));
        let (status, ..) = fixture.request("PROPFIND", "/ro/", "Depth: 1\r\n", b"");
        assert_eq!(status, 207);
        let (status, ..) = fixture.request("COPY", "/ro/kept.txt", out.as_str(), b"");
        assert_eq!(status, 201);
        assert_eq!(
            fs::read(fixture.root.join("writable/moved.txt")).unwrap(),
            b"kept"
        );
        // Where it may be written, the same requests work.
        let (status, ..) = fixture.request("LOCK", "/My%20Files/hello.txt", "", b"");
        assert_eq!(status, 200);
        let (status, ..) = fixture.request("PROPPATCH", "/My%20Files/hello.txt", "", b"");
        assert_eq!(status, 207);
    }

    #[test]
    fn a_large_file_is_read_in_ranges() {
        let fixture = fixture("ranges");
        let big: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        fs::write(fixture.root.join("readonly/big.bin"), &big).unwrap();
        let (status, head, body) =
            fixture.request("GET", "/ro/big.bin", "Range: bytes=1000000-1999999\r\n", b"");
        assert_eq!(status, 206, "{head}");
        assert_eq!(body, big[1_000_000..2_000_000]);
        let (status, _, body) = fixture.request("GET", "/ro/big.bin", "Range: bytes=2999990-\r\n", b"");
        assert_eq!((status, body.as_slice()), (206, &big[2_999_990..]));
        let (status, _, body) = fixture.request("GET", "/ro/big.bin", "", b"");
        assert_eq!((status, body.len()), (200, big.len()));
    }

    #[test]
    fn a_connection_carries_many_requests_and_chunked_uploads() {
        let fixture = fixture("connection");
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, fixture.server.port)).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let prefix = fixture.prefix();
        write!(
            stream,
            "PUT {prefix}/My%20Files/chunked.txt HTTP/1.1\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n"
        )
        .unwrap();
        let (status, ..) = read_response(&mut reader, false);
        assert_eq!(status, 100);
        stream
            .write_all(b"5\r\nhello\r\n7;note\r\n, there\r\n0\r\n\r\n")
            .unwrap();
        let (status, head, _) = read_response(&mut reader, false);
        assert_eq!(status, 201);
        assert!(head.contains("Connection: keep-alive"));
        write!(
            stream,
            "OPTIONS {prefix}/ HTTP/1.1\r\n\r\nGET {prefix}/My%20Files/chunked.txt HTTP/1.1\r\n\r\n"
        )
        .unwrap();
        let (status, head, _) = read_response(&mut reader, false);
        assert!(status == 200 && head.contains("DAV: 1, 2"));
        let (status, _, body) = read_response(&mut reader, false);
        assert_eq!((status, body.as_slice()), (200, &b"hello, there"[..]));
        // Shares change while it runs.
        fixture.server.share(&[]);
        write!(stream, "GET {prefix}/My%20Files/chunked.txt HTTP/1.1\r\n\r\n").unwrap();
        let (status, ..) = read_response(&mut reader, false);
        assert_eq!(status, 404);
        // No upload is left behind.
        assert_eq!(fs::read_dir(fixture.root.join("uploads")).unwrap().count(), 0);
    }

    #[test]
    fn copies_replace_links_without_following_them() {
        let fixture = fixture("links");
        let (from, link) = (
            fixture.root.join("uploads/from"),
            fixture.root.join("writable/escape"),
        );
        fs::write(&from, b"new").unwrap();
        std::os::unix::fs::symlink(
            fixture.root.join("outside/secret.txt"),
            fixture.root.join("writable/file"),
        )
        .unwrap();
        // As a move between two file systems does it.
        copy_into_place(&from, &fixture.root.join("writable/file"), true).unwrap();
        assert_eq!(
            fs::read(fixture.root.join("outside/secret.txt")).unwrap(),
            b"secret"
        );
        assert!(
            !fs::symlink_metadata(fixture.root.join("writable/file"))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(fs::read(fixture.root.join("writable/file")).unwrap(), b"new");
        // A folder in place of a link to one.
        copy_into_place(&fixture.root.join("writable/sub"), &link, false).unwrap_err();
        fs::remove_file(&link).unwrap();
        copy_into_place(&fixture.root.join("writable/sub"), &link, false).unwrap();
        assert!(link.is_dir() && fixture.root.join("outside/secret.txt").exists());
        // Nothing is left half copied.
        let names: Vec<_> = fs::read_dir(fixture.root.join("writable"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(
            names.iter().all(|name| !name.to_string_lossy().starts_with('.')),
            "{names:?}"
        );
    }

    /// The names in the folder at `path`, as it holds them.
    fn names(path: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(path)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn make_pipe(path: &Path) {
        let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
    }

    #[test]
    fn a_name_that_differs_in_case_alone_is_renamed() {
        let fixture = fixture("case");
        let destination = |path: &str| format!("Destination: {}{path}\r\n", fixture.prefix());
        // On a file system that ignores case, the destination is the source by another name: it is
        // renamed, and not removed as something in the way.
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/hello.txt",
            &format!("{}Overwrite: T\r\n", destination("/My%20Files/HELLO.txt")),
            b"",
        );
        assert_eq!(status, 201);
        let names = names(&fixture.root.join("writable"));
        assert!(
            names.contains(&"HELLO.txt".into()) && !names.contains(&"hello.txt".into()),
            "{names:?}"
        );
        assert_eq!(
            fs::read(fixture.root.join("writable/HELLO.txt")).unwrap(),
            b"hello, world"
        );
        // A copy onto itself is refused, and one onto another name made.
        let (status, ..) = fixture.request(
            "COPY",
            "/My%20Files/HELLO.txt",
            &destination("/My%20Files/hello.txt"),
            b"",
        );
        assert!(matches!(status, 403 | 201), "{status}");
        assert_eq!(
            fs::read(fixture.root.join("writable/HELLO.txt")).unwrap(),
            b"hello, world"
        );
        // A folder, even where it may not be replaced.
        fs::write(fixture.root.join("writable/sub/kept.txt"), b"kept").unwrap();
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/sub",
            &format!("{}Overwrite: F\r\n", destination("/My%20Files/SUB")),
            b"",
        );
        assert_eq!(status, 201);
        assert_eq!(
            fs::read(fixture.root.join("writable/SUB/kept.txt")).unwrap(),
            b"kept"
        );
        // Two links of one file are two entries: the one moved replaces the other.
        fs::hard_link(
            fixture.root.join("writable/HELLO.txt"),
            fixture.root.join("writable/linked.txt"),
        )
        .unwrap();
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/linked.txt",
            &destination("/My%20Files/HELLO.txt"),
            b"",
        );
        assert_eq!(status, 204);
        assert!(!fixture.root.join("writable/linked.txt").exists());
        assert_eq!(
            fs::read(fixture.root.join("writable/HELLO.txt")).unwrap(),
            b"hello, world"
        );
        // Even when the name differs in case alone, which a rename alone would leave as it is.
        fs::hard_link(
            fixture.root.join("writable/HELLO.txt"),
            fixture.root.join("writable/linked.txt"),
        )
        .unwrap();
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/linked.txt",
            &destination("/My%20Files/hello.txt"),
            b"",
        );
        assert!(matches!(status, 201 | 204), "{status}");
        assert!(!fixture.root.join("writable/linked.txt").exists());
        assert_eq!(
            fs::read(fixture.root.join("writable/hello.txt")).unwrap(),
            b"hello, world"
        );
        // So is one name in a folder that a link leads to as well.
        std::os::unix::fs::symlink(
            fixture.root.join("writable/SUB"),
            fixture.root.join("writable/to-sub"),
        )
        .unwrap();
        let (status, ..) = fixture.request(
            "MOVE",
            "/My%20Files/to-sub/kept.txt",
            &destination("/My%20Files/SUB/kept.txt"),
            b"",
        );
        assert_eq!(status, 403);
        assert!(fixture.root.join("writable/SUB/kept.txt").exists());
    }

    #[test]
    fn nothing_is_moved_onto_a_folder_that_it_is_in() {
        let fixture = fixture("ancestor");
        fs::create_dir(fixture.root.join("writable/sub/inner")).unwrap();
        fs::write(fixture.root.join("writable/sub/inner/a.txt"), b"a").unwrap();
        std::os::unix::fs::symlink(
            fixture.root.join("writable/sub"),
            fixture.root.join("writable/to-sub"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            fixture.root.join("writable/sub/inner"),
            fixture.root.join("writable/to-inner"),
        )
        .unwrap();
        for (method, path, destination) in [
            ("MOVE", "/My%20Files/sub/inner", "/My%20Files/sub"),
            ("COPY", "/My%20Files/sub/inner", "/My%20Files/sub"),
            ("MOVE", "/My%20Files/to-sub/inner", "/My%20Files/sub"),
            ("MOVE", "/My%20Files/sub/inner/a.txt", "/My%20Files/sub"),
            // Nor into itself, through a link.
            ("COPY", "/My%20Files/sub", "/My%20Files/to-sub/inner/copy"),
            // Nor through a link to a folder inside it.
            ("COPY", "/My%20Files/sub", "/My%20Files/to-inner/copy"),
            ("MOVE", "/My%20Files/sub", "/My%20Files/to-inner/copy"),
        ] {
            let (status, ..) = fixture.request(
                method,
                path,
                &format!("Destination: {}{destination}\r\n", fixture.prefix()),
                b"",
            );
            assert_eq!(status, 409, "{method} {path} {destination}");
            assert_eq!(
                fs::read(fixture.root.join("writable/sub/inner/a.txt")).unwrap(),
                b"a"
            );
        }
        assert_eq!(names(&fixture.root.join("writable/sub/inner")), ["a.txt"]);
    }

    #[test]
    fn pipes_are_neither_read_nor_copied() {
        let fixture = fixture("pipe");
        make_pipe(&fixture.root.join("writable/pipe"));
        // Reading one would wait for ever, and every other request with it.
        for method in ["GET", "HEAD"] {
            let (status, ..) = fixture.request(method, "/My%20Files/pipe", "", b"");
            assert_eq!(status, 403, "{method}");
        }
        let (status, ..) = fixture.request(
            "COPY",
            "/My%20Files/pipe",
            &format!("Destination: {}/My%20Files/hello.txt\r\n", fixture.prefix()),
            b"",
        );
        assert_eq!(status, 403);
        assert_eq!(
            fs::read(fixture.root.join("writable/hello.txt")).unwrap(),
            b"hello, world"
        );
        // A copy of a folder leaves it out.
        fs::rename(
            fixture.root.join("writable/pipe"),
            fixture.root.join("writable/sub/pipe"),
        )
        .unwrap();
        let (status, ..) = fixture.request(
            "COPY",
            "/My%20Files/sub",
            &format!("Destination: {}/My%20Files/copy\r\n", fixture.prefix()),
            b"",
        );
        assert_eq!(status, 201);
        assert!(names(&fixture.root.join("writable/copy")).is_empty());
        let (status, ..) = fixture.request("PROPFIND", "/My%20Files/", "Depth: 1\r\n", b"");
        assert_eq!(status, 207);
    }

    #[test]
    fn a_link_is_copied_as_what_it_points_to() {
        let fixture = fixture("copylink");
        fs::write(fixture.root.join("writable/target.txt"), b"precious").unwrap();
        let (status, ..) = fixture.request(
            "COPY",
            "/My%20Files/inside",
            &format!("Destination: {}/My%20Files/target.txt\r\n", fixture.prefix()),
            b"",
        );
        assert_eq!(status, 204);
        let target = fixture.root.join("writable/target.txt");
        assert!(!fs::symlink_metadata(&target).unwrap().is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"hello, world");
        // What is replaced stays if nothing takes its place.
        fs::write(&target, b"precious").unwrap();
        replace(&fixture.root.join("writable/missing"), &target, false).unwrap_err();
        replace(&fixture.root.join("writable/missing"), &target, true).unwrap_err();
        assert_eq!(fs::read(&target).unwrap(), b"precious");
        replace(&fixture.root.join("writable/sub"), &target, false).unwrap();
        assert!(target.is_dir() && fixture.root.join("writable/sub").is_dir());
        assert_eq!(
            names(&fixture.root.join("writable")),
            ["escape", "hello.txt", "inside", "sub", "target.txt"]
        );
    }

    #[test]
    fn a_move_between_file_systems_keeps_links_and_refuses_what_it_cannot_make() {
        let fixture = fixture("crossmove");
        let (from, to) = (
            fixture.root.join("writable/sub"),
            fixture.root.join("readonly/moved"),
        );
        fs::write(from.join("a.txt"), b"a").unwrap();
        std::os::unix::fs::symlink("a.txt", from.join("link")).unwrap();
        std::os::unix::fs::symlink(fixture.root.join("outside"), from.join("out")).unwrap();
        make_pipe(&from.join("pipe"));
        // As a move between two file systems does it.
        copy_into_place(&from, &to, true).unwrap_err();
        assert!(!to.exists());
        assert_eq!(names(&from), ["a.txt", "link", "out", "pipe"]);
        assert_eq!(names(&fixture.root.join("readonly")), ["kept.txt"]);
        fs::remove_file(from.join("pipe")).unwrap();
        copy_into_place(&from, &to, true).unwrap();
        assert_eq!(names(&to), ["a.txt", "link", "out"]);
        assert_eq!(fs::read_link(to.join("link")).unwrap(), Path::new("a.txt"));
        assert_eq!(
            fs::read_link(to.join("out")).unwrap(),
            fixture.root.join("outside")
        );
        // A link that is moved stays one.
        copy_into_place(&from.join("link"), &fixture.root.join("readonly/link"), true).unwrap();
        assert!(
            fs::symlink_metadata(fixture.root.join("readonly/link"))
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn names_that_xml_cannot_hold_are_listed_without_them() {
        let fixture = fixture("names");
        fs::write(fixture.root.join("writable/a\u{1}b"), b"").unwrap();
        let (status, _, body) = fixture.request("PROPFIND", "/My%20Files/", "Depth: 1\r\n", b"");
        assert_eq!(status, 207);
        let body = String::from_utf8(body).unwrap();
        assert!(!body.contains('\u{1}'), "{body}");
        assert!(body.contains("/My%20Files/a%01b</D:href>"));
        assert!(body.contains("<D:displayname>hello.txt</D:displayname>"));
        // Nor these, which some file systems take.
        assert!(xml_can_hold("tab\tand ü 🎉") && !xml_can_hold("\u{1b}") && !xml_can_hold("\u{FFFF}"));
    }

    #[test]
    fn dates_and_ranges_are_written_as_http_has_them() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_700_000_000), "Tue, 14 Nov 2023 22:13:20 GMT");
        assert_eq!(iso_date(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(byte_range("bytes=0-0", 10), Some((0, 0)));
        assert_eq!(byte_range("bytes=5-100", 10), Some((5, 9)));
        assert_eq!(byte_range("bytes=-100", 10), Some((0, 9)));
        assert_eq!(byte_range("bytes=10-", 10), None);
        assert_eq!(byte_range("items=0-1", 10), None);
        assert_eq!(decode("a%20b%2Fc"), Some("a b/c".into()));
        assert_eq!(decode("%zz"), None);
        assert_eq!(encode("a b/ü"), "a%20b%2F%C3%BC");
        assert_eq!(strip_target("http://10.0.2.2:80/x/y?q"), Some("/x/y"));
        assert_eq!(strip_target("/x"), Some("/x"));
        assert_eq!(strip_target("x"), None);
    }
}
