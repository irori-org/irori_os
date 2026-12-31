//! The Files extension (`docs/specs/files.md`): a page to see and change the files in
//! Irori's config folder.
//!
//! Irori doesn't isolate extensions, so the limits on what the page can reach are here:
//! [`rules`] says what may be done with a name, [`root`] opens files without leaving the folder
//! and applies the rules to what it opened, and [`kept`] holds what a mistake is undone from.

pub mod kept;
pub mod root;
pub mod rules;

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use irori_protocol::engine::{Caller, Incoming};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::sync::mpsc;

use crate::kept::{Kind, Store};
use crate::root::{LARGEST, Root, too_large};
use crate::rules::Access;

/// The largest text opened in the editor. Saving sends it in one message, and Irori reads
/// messages of up to 2 MB from a page.
pub const LARGEST_TEXT: u64 = 512 * 1024;
/// The largest picture shown.
const LARGEST_PICTURE: u64 = 4 * 1024 * 1024;
/// How much of a file travels in one message.
pub const PART: u64 = 1024 * 1024;
/// How many uploads may be underway.
const MOST_UPLOADS: usize = 2;
/// After how many seconds without a part an upload is given up.
const UPLOAD_IDLE: i64 = 120;

/// The answer to a save of a file that is no longer what the page opened. The page tells it from
/// other errors by its first word.
pub const CHANGED: &str = "changed: Irori or another program changed this file after you opened it";

/// An unused name: 32 characters no one can guess.
pub fn random_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("no random numbers: {e}"))?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// A file on its way from the page.
#[derive(Debug)]
struct Upload {
    id: String,
    path: String,
    size: u64,
    bytes: Vec<u8>,
    last: i64,
}

/// The extension: the config folder and what is kept of it.
#[derive(Debug)]
pub struct Files {
    root: Root,
    kept: Store,
    uploads: Vec<Upload>,
}

#[derive(Debug, Deserialize)]
struct At {
    path: String,
}

#[derive(Debug, Deserialize)]
struct Save {
    path: String,
    text: String,
    /// The `hash` of what the page opened; none for a new file.
    #[serde(default)]
    hash: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Rename {
    path: String,
    to: String,
}

#[derive(Debug, Deserialize)]
struct Download {
    path: String,
    offset: u64,
    /// The `mark` of the first part; none when asking for it.
    #[serde(default)]
    mark: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Begin {
    path: String,
    size: u64,
}

#[derive(Debug, Deserialize)]
struct Part {
    id: String,
    offset: u64,
    data: String,
}

#[derive(Debug, Deserialize)]
struct Finish {
    id: String,
    path: String,
    /// Whether the person agreed to replace the file that has this name.
    #[serde(default)]
    replace: bool,
}

#[derive(Debug, Deserialize)]
struct Which {
    id: String,
}

/// One of the kept files, to be restored or removed. The path is in the activity log, as the page
/// says it here: it has to be the kept file's.
#[derive(Debug, Deserialize)]
struct Chosen {
    id: String,
    path: String,
}

fn read<T: DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|e| format!("the question doesn't fit: {e}"))
}

impl Files {
    pub fn new(root: Root, kept: Store) -> Self {
        Self {
            root,
            kept,
            uploads: Vec::new(),
        }
    }

    /// Answers one question from the page. Irori only passes on an owner's; anyone else's is
    /// refused here as well.
    pub fn answer(
        &mut self,
        caller: &Caller,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        if !caller.owner {
            return Err("only an owner can use this page".to_owned());
        }
        match method {
            "files.list" => self.list(&read::<At>(params)?.path),
            "files.read" => self.open(&read::<At>(params)?.path),
            "files.save" => self.save(read(params)?),
            "files.make_folder" => {
                let path = read::<At>(params)?.path;
                self.root.make_folder(&rules::parts(&path)?)?;
                Ok(Value::Null)
            }
            "files.rename" => self.rename(&read(params)?),
            "files.delete" => self.delete(&read::<At>(params)?.path),
            "files.download" => self.download(&read(params)?),
            "files.upload_begin" => self.upload_begin(read(params)?),
            "files.upload_part" => self.upload_part(&read(params)?),
            "files.upload" => self.upload_finish(read(params)?),
            "files.upload_cancel" => {
                let id = read::<Which>(params)?.id;
                self.uploads.retain(|upload| upload.id != id);
                Ok(Value::Null)
            }
            "files.versions" => {
                let path = read::<At>(params)?.path;
                // Versions of a file that is locked by now are locked with it.
                self.root.file(&rules::parts(&path)?)?;
                Ok(json!({ "versions": self.kept.versions(&path) }))
            }
            "files.bin" => {
                self.kept.tidy(now());
                Ok(json!({ "deleted": self.kept.deleted(), "days": kept::DAYS }))
            }
            "files.kept" => self.look_at_kept(&read::<Which>(params)?.id),
            "files.restore" => self.restore(&read(params)?),
            "files.forget" => {
                let chosen = read(params)?;
                self.chosen(&chosen)?;
                self.kept.forget(&chosen.id)?;
                Ok(Value::Null)
            }
            other => Err(format!("there is no `{other}`")),
        }
    }

    fn list(&self, path: &str) -> Result<Value, String> {
        let parts = rules::parts(path)?;
        let listing = self.root.list(&parts)?;
        Ok(json!({
            "path": path,
            "entries": listing.entries,
            "more": listing.more,
            // Whether files can be added here. Every folder that can be listed can be added to,
            // but the dashboards.
            "writable": rules::access(&parts, true) >= Access::Edit
                && parts.first().is_none_or(|first| rules::fold(first) != "dashboards"),
        }))
    }

    /// A file to look at or edit: its text, a picture, or neither.
    fn open(&self, path: &str) -> Result<Value, String> {
        let parts = rules::parts(path)?;
        let mut file = self.root.file(&parts)?;
        let mut answer = json!({
            "path": path,
            "size": file.size,
            "modified": file.modified,
            "access": file.access,
        });
        let name = parts.last().map(String::as_str).unwrap_or_default();
        if let Some(kind) = picture(name) {
            if file.size <= LARGEST_PICTURE {
                let data = BASE64.encode(file.bytes()?);
                answer["picture"] = format!("data:{kind};base64,{data}").into();
            }
        } else if file.size <= LARGEST_TEXT {
            let bytes = file.bytes()?;
            if let Some(text) = text(&bytes) {
                answer["hash"] = hash(&bytes).into();
                answer["text"] = text.into();
            }
        }
        Ok(answer)
    }

    fn save(&mut self, save: Save) -> Result<Value, String> {
        if save.text.len() as u64 > LARGEST_TEXT {
            return Err(format!(
                "a text can be at most {} KB to be saved here",
                LARGEST_TEXT / 1024
            ));
        }
        let expected = save.hash;
        let bytes = save.text.into_bytes();
        check(&save.path, &bytes)?;
        self.put(&save.path, &bytes, None, |old| match (old, &expected) {
            (None, None) => Ok(()),
            (Some(old), Some(hash_then)) if hash(old) == *hash_then => Ok(()),
            (Some(_), None) => Err("a file already has this name".to_owned()),
            _ => Err(CHANGED.to_owned()),
        })?;
        Ok(json!({ "hash": hash(&bytes) }))
    }

    /// Writes a file, after `agreed` has seen what is there now, and keeps that as a version.
    /// `mode` is for a file that isn't there: the permissions it had.
    fn put(
        &mut self,
        path: &str,
        bytes: &[u8],
        mode: Option<u32>,
        agreed: impl FnOnce(Option<&[u8]>) -> Result<(), String>,
    ) -> Result<(), String> {
        let parts = rules::parts(path)?;
        let mut before = self.root.replaced(&parts)?;
        let old = before.as_mut().map(root::Opened::bytes).transpose()?;
        agreed(old.as_deref())?;
        if let (Some(old), Some(before)) = (&old, &before) {
            if old == bytes {
                return Ok(());
            }
            self.kept
                .keep(Kind::Version, path, old, before.mode, now())?;
        }
        self.root.write(&parts, bytes, before.as_ref(), mode)
    }

    fn rename(&mut self, rename: &Rename) -> Result<Value, String> {
        let to = self
            .root
            .rename(&rules::parts(&rename.path)?, &rename.to)?
            .join("/");
        if let Err(error) = self.kept.renamed(&rename.path, &to) {
            // The file has its new name; only its versions are still under the old one.
            tracing::warn!("after renaming: {error}");
        }
        Ok(json!({ "path": to }))
    }

    fn delete(&mut self, path: &str) -> Result<Value, String> {
        let parts = rules::parts(path)?;
        if self.root.removable(&parts)? {
            self.root.delete_folder(&parts)?;
        } else {
            let mut file = self.root.file(&parts)?;
            let bytes = file.bytes()?;
            // In the bin before it is gone from its place, so a failure in between loses nothing.
            let id = self
                .kept
                .keep(Kind::Deleted, path, &bytes, file.mode, now())?;
            if let Err(error) = self.root.delete_file(&parts, &file) {
                // Still in its place, so not in the bin.
                if let Err(error) = self.kept.forget(&id) {
                    tracing::warn!("after not deleting: {error}");
                }
                return Err(error);
            }
        }
        Ok(Value::Null)
    }

    fn download(&self, ask: &Download) -> Result<Value, String> {
        let mut file = self.root.file(&rules::parts(&ask.path)?)?;
        if file.size > LARGEST {
            return Err(too_large());
        }
        let mark = file.mark();
        if ask.mark.as_ref().is_some_and(|first| *first != mark) {
            return Err("this file changed while it was being downloaded; try again".to_owned());
        }
        let data = file.part(ask.offset, PART)?;
        Ok(json!({ "data": BASE64.encode(data), "size": file.size, "mark": mark }))
    }

    fn upload_begin(&mut self, begin: Begin) -> Result<Value, String> {
        if begin.size > LARGEST {
            return Err(too_large());
        }
        let at = now();
        self.uploads.retain(|upload| upload.last + UPLOAD_IDLE > at);
        if self.uploads.len() >= MOST_UPLOADS {
            return Err("other uploads are underway; try again when they are done".to_owned());
        }
        // Said before the file is sent, not after.
        let there = self.root.replaced(&rules::parts(&begin.path)?)?.is_some();
        let id = random_id()?;
        self.uploads.push(Upload {
            id: id.clone(),
            path: begin.path,
            size: begin.size,
            bytes: Vec::new(),
            last: at,
        });
        Ok(json!({ "id": id, "exists": there, "part": PART }))
    }

    fn upload_part(&mut self, part: &Part) -> Result<Value, String> {
        let upload = self
            .uploads
            .iter_mut()
            .find(|upload| upload.id == part.id)
            .ok_or("this upload is no longer underway; start it again")?;
        let data = BASE64
            .decode(&part.data)
            .map_err(|_| "this part of the file did not arrive whole".to_owned())?;
        if upload.bytes.len() as u64 != part.offset || part.offset + data.len() as u64 > upload.size
        {
            return Err("the parts of the file did not arrive in order; start again".to_owned());
        }
        upload.bytes.extend(data);
        upload.last = now();
        Ok(Value::Null)
    }

    fn upload_finish(&mut self, finish: Finish) -> Result<Value, String> {
        let at = self
            .uploads
            .iter()
            // The path is in the activity log, as the page says it here: it has to be the one
            // that is written.
            .position(|upload| upload.id == finish.id && upload.path == finish.path)
            .ok_or("this upload is no longer underway; start it again")?;
        let upload = self.uploads.remove(at);
        if upload.bytes.len() as u64 != upload.size {
            return Err("the file did not arrive whole; upload it again".to_owned());
        }
        check(&upload.path, &upload.bytes)?;
        self.put(&upload.path, &upload.bytes, None, |old| {
            if old.is_some() && !finish.replace {
                return Err("a file already has this name".to_owned());
            }
            Ok(())
        })?;
        Ok(Value::Null)
    }

    fn look_at_kept(&self, id: &str) -> Result<Value, String> {
        let (kept, bytes) = self.kept.get(id)?;
        // A rule that has become stricter since holds for what was kept before it.
        if rules::access(&rules::parts(&kept.path)?, false) <= Access::Locked {
            return Err("this can't be opened here".to_owned());
        }
        let text = (bytes.len() as u64 <= LARGEST_TEXT)
            .then(|| text(&bytes))
            .flatten();
        Ok(json!({ "kept": kept, "text": text }))
    }

    fn chosen(&self, chosen: &Chosen) -> Result<kept::Kept, String> {
        self.kept
            .find(&chosen.id)
            .filter(|kept| kept.path == chosen.path)
            .cloned()
            .ok_or_else(|| "this is no longer kept".to_owned())
    }

    /// Puts a version or a deleted file back. What is there now becomes a version itself. The
    /// text isn't checked: the file was as it was.
    fn restore(&mut self, chosen: &Chosen) -> Result<Value, String> {
        let kept = self.chosen(chosen)?;
        let (_, bytes) = self.kept.get(&kept.id)?;
        match kept.kind {
            Kind::Version => self.put(&kept.path, &bytes, kept.mode, |_| Ok(()))?,
            Kind::Deleted => {
                let parts = rules::parts(&kept.path)?;
                for depth in 1..parts.len() {
                    if !self.root.has_folder(&parts[..depth]) {
                        self.root.make_folder(&parts[..depth])?;
                    }
                }
                self.put(&kept.path, &bytes, kept.mode, |old| match old {
                    None => Ok(()),
                    Some(_) => {
                        Err("another file has this name now; rename that one first".to_owned())
                    }
                })?;
                if let Err(error) = self.kept.forget(&kept.id) {
                    tracing::warn!("after restoring: {error}");
                }
            }
        }
        Ok(json!({ "path": kept.path }))
    }
}

/// The type of a picture a browser can show, by its name. An SVG is text here, to be edited.
fn picture(name: &str) -> Option<&'static str> {
    let (_, ending) = name.rsplit_once('.')?;
    Some(match ending.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// `bytes` as text, if that is what they are.
fn text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    let odd = |c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}');
    (!text.chars().any(odd)).then_some(text)
}

/// Refuses a TOML or JSON file that can't be read as one. Whether it says something Irori
/// accepts is Irori's to check, when it reads the file.
fn check(path: &str, bytes: &[u8]) -> Result<(), String> {
    let ending = path
        .rsplit_once('.')
        .map(|(_, ending)| ending.to_ascii_lowercase());
    let kind = match ending.as_deref() {
        Some("toml") => "TOML",
        Some("json") => "JSON",
        _ => return Ok(()),
    };
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format!("this is not a {kind} file: it is not text"))?;
    let wrong = if kind == "TOML" {
        toml::from_str::<toml::Table>(text).err().map(|error| {
            let line = error
                .span()
                .and_then(|span| text.get(..span.start))
                .map_or(1, |before| before.matches('\n').count() + 1);
            (line, error.message().to_owned())
        })
    } else {
        serde_json::from_str::<serde::de::IgnoredAny>(text)
            .err()
            .map(|error| {
                let said = error.to_string();
                let said = said.split(" at line ").next().unwrap_or_default();
                (error.line().max(1), said.to_owned())
            })
    };
    match wrong {
        None => Ok(()),
        // The page marks the line it reads here.
        Some((line, why)) => Err(format!("line {line}: this is not valid {kind}: {why}")),
    }
}

/// Runs the extension until Irori stops it.
pub async fn run() -> Result<(), String> {
    let (_, _client, mut incoming) = irori_protocol::engine::connect_stdio()
        .await
        .map_err(|e| e.to_string())?;
    let folder = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let config =
        folder("IRORI_CONFIG_DIR").ok_or("Irori did not say where its config folder is")?;
    let own = folder("IRORI_EXTENSION_DATA").ok_or("Irori did not say where to keep versions")?;
    // Irori makes its config folder on the first write; this page may be first.
    std::fs::create_dir_all(&config)
        .map_err(|e| format!("cannot make the config folder {}: {e}", config.display()))?;
    let mut kept = Store::open(&own)?;
    kept.tidy(now());
    // `$DATA/extension-data/files`: the data folder is two above.
    let data = own.parent().and_then(std::path::Path::parent);
    let mut files = Files::new(Root::open(&config, data)?, kept);
    tracing::info!("files started");
    serve(&mut files, &mut incoming).await;
    Ok(())
}

/// Answers the page's questions until Irori says to stop or is gone.
pub async fn serve(files: &mut Files, incoming: &mut mpsc::UnboundedReceiver<Incoming>) {
    while let Some(message) = incoming.recv().await {
        match message {
            Incoming::App(mut request) => {
                let params = std::mem::take(&mut request.params);
                let answer = files.answer(&request.caller, &request.method, params);
                request.answer(answer);
            }
            Incoming::Stop => break,
            Incoming::StateChanged { .. } | Incoming::RegistryChanged | Incoming::Missed { .. } => {
            }
        }
    }
}
