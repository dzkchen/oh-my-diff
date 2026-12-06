use crate::resource_data::{RESOURCE_BYTES, RESOURCE_RECORDS, ResourceStore};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Seek};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::SystemTime;

pub const BLOB_BYTES: usize = 16 * 1024 * 1024;
pub const IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const SVG_BYTES: usize = 1024 * 1024;
pub const BLOB_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
pub const BLOB_ENTRIES: usize = 4096;
pub const ROTATING_RECORDS: usize = 1024;
const ROTATING_KEEP: usize = 768;
const PRUNE_WRITES: u32 = 16;
const ORPHAN_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

fn svg(bytes: &[u8]) -> Result<(), &'static str> {
    use quick_xml::events::Event;
    use quick_xml::name::{Namespace, ResolveResult};
    if bytes.len() > SVG_BYTES {
        return Err("svg_too_large");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "svg_not_utf8")?;
    let external = |value: &str| {
        let value = value.to_ascii_lowercase();
        ["@import", "@font-face", "image-set(", "src(", "\\"]
            .iter()
            .any(|token| value.contains(token))
            || value.split("url(").skip(1).any(|rest| {
                !rest
                    .trim_start()
                    .trim_start_matches(['"', '\''])
                    .starts_with('#')
            })
    };
    let mut reader = quick_xml::NsReader::from_str(text);
    let (mut root, mut style) = (false, None::<String>);
    loop {
        let (namespace, event) = reader
            .read_resolved_event()
            .map(|(namespace, event)| {
                let svg = matches!(
                    namespace,
                    ResolveResult::Unbound
                        | ResolveResult::Bound(Namespace(b"http://www.w3.org/2000/svg"))
                );
                (svg, event)
            })
            .map_err(|_| "svg_malformed")?;
        let open = matches!(event, Event::Start(_));
        match event {
            Event::Eof if style.is_some() => return Err("svg_malformed"),
            Event::Eof if root => return Ok(()),
            Event::Eof => return Err("svg_root_missing"),
            Event::DocType(_) => return Err("svg_doctype"),
            Event::PI(_) => return Err("svg_processing_instruction"),
            Event::Decl(_) if root => return Err("svg_processing_instruction"),
            Event::Start(element) | Event::Empty(element) => {
                let name =
                    String::from_utf8_lossy(element.local_name().as_ref()).to_ascii_lowercase();
                if !root && name != "svg" {
                    return Err("svg_root_not_svg");
                }
                if style.is_some()
                    || !namespace
                    || matches!(
                        name.as_str(),
                        "script"
                            | "foreignobject"
                            | "iframe"
                            | "object"
                            | "embed"
                            | "audio"
                            | "video"
                    )
                {
                    return Err("svg_element_forbidden");
                }
                root = true;
                if open && name == "style" {
                    style = Some(String::new());
                }
                for attribute in element.attributes() {
                    let attribute = attribute.map_err(|_| "svg_malformed")?;
                    let key = attribute.key.local_name().as_ref().to_ascii_lowercase();
                    let value = attribute
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map_err(|_| "svg_malformed")?;
                    let animation = name.starts_with("animate") || name == "set";
                    if key.starts_with(b"on")
                        || animation
                            && key == b"attributename"
                            && value.to_ascii_lowercase().starts_with("on")
                    {
                        return Err("svg_event_handler");
                    }
                    if matches!(
                        key.as_slice(),
                        b"src" | b"srcset" | b"data" | b"action" | b"formaction" | b"ping"
                    ) {
                        return Err("svg_attribute_forbidden");
                    }
                    if key == b"href"
                        && !["#", "data:image/png;base64,", "data:image/jpeg;base64,"]
                            .iter()
                            .any(|prefix| value.starts_with(prefix))
                        || animation
                            && key == b"attributename"
                            && value.to_ascii_lowercase().ends_with("href")
                    {
                        return Err("svg_href_external");
                    }
                    if external(&value) {
                        return Err("svg_url_external");
                    }
                }
            }
            Event::Text(text) => {
                if let Some(css) = style.as_mut() {
                    css.push_str(&text.decode().map_err(|_| "svg_malformed")?);
                }
            }
            Event::CData(data) => {
                if let Some(css) = style.as_mut() {
                    css.push_str(&data.decode().map_err(|_| "svg_malformed")?);
                }
            }
            Event::GeneralRef(_) if style.is_some() => return Err("svg_url_external"),
            Event::End(_) if style.take().is_some_and(|css| external(&css)) => {
                return Err("svg_url_external");
            }
            _ => {}
        }
    }
}

static VERIFIED: LazyLock<Mutex<BTreeMap<PathBuf, (crate::FileStamp, bool)>>> =
    LazyLock::new(Default::default);

fn verified(path: &Path, stamp: crate::FileStamp) -> Option<bool> {
    VERIFIED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(path)
        .filter(|(known, _)| *known == stamp)
        .map(|(_, utf8)| *utf8)
}

fn blob_usage(directory: &Path) -> io::Result<(usize, u64)> {
    let (mut entries, mut total) = (0, 0u64);
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.path().extension().is_some_and(|e| e == "bin") {
            entries += 1;
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok((entries, total))
}

impl ResourceStore<'_> {
    fn blob_directory(&self) -> io::Result<PathBuf> {
        crate::workspace::private_path(&self.directory()?, &["blobs"], "blob_directory_invalid")
    }

    pub(crate) fn rotating_directory(&self) -> io::Result<PathBuf> {
        crate::workspace::private_path(&self.directory()?, &["rotating"], "blob_directory_invalid")
    }
}

fn prune_rotating(directory: &std::path::Path, limit: u64) -> io::Result<()> {
    let (mut records, mut bins, mut total) = (Vec::new(), Vec::new(), 0u64);
    for entry in fs::read_dir(directory)?.filter_map(Result::ok) {
        let metadata = entry.metadata()?;
        match entry.path().extension().and_then(|e| e.to_str()) {
            Some("json") => records.push((metadata.modified()?, entry.path())),
            Some("bin") => {
                total += metadata.len();
                bins.push((metadata.modified()?, entry.path(), metadata.len()));
            }
            _ => {}
        }
    }
    if records.len() <= ROTATING_RECORDS && total <= limit {
        return Ok(());
    }
    records.sort();
    let blobs = records
        .iter()
        .map(|(_, path)| {
            fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|record| record["payload"]["blob"].as_str().map(str::to_owned))
        })
        .collect::<Vec<_>>();
    let mut live = std::collections::BTreeMap::<&str, usize>::new();
    for digest in blobs.iter().flatten() {
        *live.entry(digest).or_default() += 1;
    }
    // Only blobs that records hold count against the limit: evicting records cannot free the rest, which go once settled.
    let mut held = 0u64;
    let newest = records.last().map(|(modified, _)| *modified);
    let settled = std::time::SystemTime::now() - ORPHAN_GRACE;
    for (modified, path, size) in bins {
        let digest = path.file_stem().and_then(|stem| stem.to_str());
        if digest.is_some_and(|digest| live.contains_key(digest)) {
            held += size;
        } else if modified < settled && newest.is_none_or(|newest| modified < newest) {
            let _ = fs::remove_file(&path);
        }
    }
    let by_count = if records.len() > ROTATING_RECORDS {
        records.len() - ROTATING_KEEP
    } else {
        0
    };
    for (index, (_, path)) in records
        .iter()
        .enumerate()
        .take(records.len().saturating_sub(1))
    {
        if index >= by_count && held <= limit {
            break;
        }
        if let Some(digest) = &blobs[index]
            && let Some(users) = live.get_mut(digest.as_str())
        {
            *users -= 1;
            if *users == 0 {
                let blob = directory.join(format!("{digest}.bin"));
                let size = fs::metadata(&blob).map_or(0, |metadata| metadata.len());
                if fs::remove_file(&blob).is_ok() {
                    held = held.saturating_sub(size);
                }
            }
        }
        let _ = fs::remove_file(path);
    }
    Ok(())
}

// A sweep stats every file in the directory, so a process sweeps on its first write to one and then every PRUNE_WRITES writes or 1/16 of the byte limit.
fn prune_due(directory: &std::path::Path, bytes: usize) -> bool {
    static SINCE: std::sync::Mutex<std::collections::BTreeMap<PathBuf, (u32, u64)>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    let mut since = SINCE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (writes, written) = since
        .entry(directory.to_owned())
        .or_insert((PRUNE_WRITES - 1, 0));
    *writes += 1;
    *written += bytes as u64;
    let due = *writes >= PRUNE_WRITES || *written >= BLOB_TOTAL_BYTES / 16;
    if due {
        (*writes, *written) = (0, 0);
    }
    due
}

impl ResourceStore<'_> {
    pub fn put_blob(&self, bytes: &[u8]) -> io::Result<String> {
        if bytes.len() > BLOB_BYTES {
            return Err(io::Error::other("blob_too_large"));
        }
        let digest = crate::sha256_hex(bytes);
        let directory = self.blob_directory()?;
        let path = directory.join(format!("{digest}.bin"));
        let _lock = crate::resource_data::lock(&self.directory()?)?;
        if !path.try_exists()? {
            let over = |(entries, total): (usize, u64)| {
                entries >= BLOB_ENTRIES
                    || total.saturating_add(bytes.len() as u64) > BLOB_TOTAL_BYTES
            };
            if over(blob_usage(&directory)?) && {
                self.compact()?;
                over(blob_usage(&directory)?)
            } {
                return Err(io::Error::other("blob_store_quota"));
            }
        }
        crate::resource_data::write_fresh(&path, bytes)?;
        Ok(digest)
    }

    pub fn blob_path(&self, digest: &str) -> io::Result<PathBuf> {
        if !crate::is_sha256_hex(digest) {
            return Err(io::Error::other("blob_reference_invalid"));
        }
        let mut path = self.blob_directory()?.join(format!("{digest}.bin"));
        if !path.try_exists()? {
            path = self.rotating_directory()?.join(format!("{digest}.bin"));
        }
        let metadata =
            fs::symlink_metadata(&path).map_err(|_| io::Error::other("blob_unavailable"))?;
        if !metadata.is_file() || metadata.len() > BLOB_BYTES as u64 {
            return Err(io::Error::other("blob_invalid"));
        }
        Ok(path)
    }

    fn open_blob(&self, digest: &str) -> io::Result<(PathBuf, fs::File, crate::FileStamp)> {
        let path = self.blob_path(digest)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&path)?;
        let stamp = crate::file_stamp(&file.metadata()?);
        Ok((path, file, stamp))
    }

    pub fn blob(&self, digest: &str) -> io::Result<Vec<u8>> {
        let (path, file, stamp) = self.open_blob(digest)?;
        let mut bytes = Vec::new();
        file.take(BLOB_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        if verified(&path, stamp).is_none() {
            if crate::sha256_hex(&bytes) != digest {
                return Err(io::Error::other("blob_integrity_failed"));
            }
            let mut known = VERIFIED.lock().unwrap_or_else(PoisonError::into_inner);
            if known.len() >= 1024 {
                known.clear();
            }
            known.insert(path, (stamp, std::str::from_utf8(&bytes).is_ok()));
        }
        Ok(bytes)
    }

    /// Bytes `start..=cursor + max_bytes` of a blob's lossy UTF-8 text (all of it unless the blob is verified UTF-8), with `start` and the text's length.
    pub(crate) fn blob_window(
        &self,
        digest: &str,
        cursor: usize,
        max_bytes: usize,
    ) -> io::Result<(Vec<u8>, usize, usize)> {
        let (path, mut file, stamp) = self.open_blob(digest)?;
        let total = stamp.2 as usize;
        if verified(&path, stamp) == Some(true) {
            let start = cursor.min(total);
            let length = cursor
                .saturating_add(max_bytes)
                .saturating_add(1)
                .min(total)
                - start;
            let mut window = Vec::with_capacity(length);
            file.seek(io::SeekFrom::Start(start as u64))?;
            file.take(length as u64).read_to_end(&mut window)?;
            if window.len() != length {
                return Err(io::Error::other("blob_integrity_failed"));
            }
            return Ok((window, start, total));
        }
        let text = String::from_utf8_lossy(&self.blob(digest)?).into_owned();
        let total = text.len();
        Ok((text.into_bytes(), 0, total))
    }

    /// Evicts the oldest thread records until what they use and hold is within 3/4 of the room package records leave in each quota, then deletes settled blobs no record holds.
    pub(crate) fn compact(&self) -> io::Result<()> {
        let (directory, blobs) = (self.directory()?, self.blob_directory()?);
        let mut records = Vec::new();
        for entry in fs::read_dir(&directory)?.filter_map(Result::ok) {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let (Ok(metadata), Ok(bytes)) = (entry.metadata(), fs::read(&path)) else {
                continue;
            };
            let record = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
            let package =
                record["binding"]["thread"] == "package" && record["binding"]["generation"] == 0;
            let blob = record["payload"]["blob"].as_str().map(str::to_owned);
            records.push((metadata.modified()?, path, metadata.len(), package, blob));
        }
        records.sort();
        let mut live = BTreeMap::<String, usize>::new();
        for digest in records.iter().filter_map(|record| record.4.clone()) {
            *live.entry(digest).or_default() += 1;
        }
        let size = |digest: &str| {
            fs::metadata(blobs.join(format!("{digest}.bin")))
                .ok()
                .map(|metadata| metadata.len())
        };
        let pinned: BTreeSet<&String> = records
            .iter()
            .filter(|record| record.3)
            .filter_map(|record| record.4.as_ref())
            .collect();
        let (mut held, mut held_bytes, mut pinned_held, mut pinned_bytes) = (0u64, 0u64, 0, 0);
        for (digest, len) in live
            .keys()
            .filter_map(|digest| Some((digest, size(digest)?)))
        {
            (held, held_bytes) = (held + 1, held_bytes + len);
            if pinned.contains(digest) {
                (pinned_held, pinned_bytes) = (pinned_held + 1, pinned_bytes + len);
            }
        }
        let packages = records.iter().filter(|record| record.3);
        let (package_count, package_total) = (
            packages.clone().count() as u64,
            packages.map(|record| record.2).sum::<u64>(),
        );
        let within = |used: u64, pinned: u64, quota: u64| {
            pinned >= quota || used - pinned <= (quota - pinned) / 4 * 3
        };
        let mut count = records.len();
        let mut total = records.iter().map(|record| record.2).sum::<u64>();
        for (_, path, len, package, blob) in &records {
            if within(count as u64, package_count, RESOURCE_RECORDS as u64)
                && within(total, package_total, RESOURCE_BYTES)
                && within(held, pinned_held, BLOB_ENTRIES as u64)
                && within(held_bytes, pinned_bytes, BLOB_TOTAL_BYTES)
            {
                break;
            }
            if *package {
                continue;
            }
            match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => (count, total) = (count - 1, total - len),
            }
            if let Some(digest) = blob
                && let Some(users) = live.get_mut(digest)
            {
                *users -= 1;
                if *users == 0
                    && let Some(len) = size(digest)
                {
                    (held, held_bytes) = (held - 1, held_bytes - len);
                }
            }
        }
        let settled = SystemTime::now() - ORPHAN_GRACE;
        for entry in fs::read_dir(&blobs)?.filter_map(Result::ok) {
            let path = entry.path();
            let orphan = path.extension().is_some_and(|extension| extension == "bin")
                && path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|digest| live.get(digest).is_none_or(|users| *users == 0));
            if orphan
                && entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .is_ok_and(|modified| modified < settled)
            {
                let _ = fs::remove_file(&path);
            }
        }
        Ok(())
    }

    pub fn evidence_record(&self, arguments: Value) -> io::Result<Value> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            media_type: String,
            #[serde(default)]
            content: Option<Value>,
            #[serde(default)]
            base64: Option<String>,
            #[serde(default)]
            label: Option<String>,
        }
        let input: Input = serde_json::from_value(arguments)?;
        let invalid = || io::Error::other("evidence_record_invalid");
        if input.label.as_deref().is_some_and(|label| {
            label.is_empty() || label.len() > 128 || label.chars().any(char::is_control)
        }) {
            return Err(invalid());
        }
        match (input.media_type.as_str(), input.content, input.base64) {
            ("application/json", Some(content), None) => Ok(
                json!({"media_type": input.media_type, "label": input.label, "content": content}),
            ),
            ("text/plain", Some(Value::String(text)), None) => {
                Ok(json!({"media_type": input.media_type, "label": input.label, "content": text}))
            }
            (
                media @ ("image/png" | "image/jpeg" | "image/svg+xml" | "application/octet-stream"),
                None,
                Some(encoded),
            ) => {
                let bytes = STANDARD.decode(encoded.as_bytes()).map_err(|_| invalid())?;
                let signature = match media {
                    "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
                    "image/svg+xml" => {
                        svg(&bytes).map_err(|reason| {
                            io::Error::other(format!("evidence_record_invalid: {reason}"))
                        })?;
                        true
                    }
                    _ => true,
                };
                if !signature || media.starts_with("image/") && bytes.len() > IMAGE_BYTES {
                    return Err(invalid());
                }
                let blob = self.put_blob(&bytes)?;
                Ok(
                    json!({"media_type": media, "label": input.label, "blob": blob, "bytes": bytes.len()}),
                )
            }
            _ => Err(invalid()),
        }
    }

    pub fn text_evidence(
        &self,
        label: &str,
        text: &str,
    ) -> io::Result<crate::resource_data::ResourceRef> {
        if text.len() > BLOB_BYTES {
            return Err(io::Error::other("blob_too_large"));
        }
        let directory = self.rotating_directory()?;
        let blob = crate::sha256_hex(text.as_bytes());
        crate::fsio::write_if_changed(&directory.join(format!("{blob}.bin")), text.as_bytes())?;
        let record = self.record(
            "evidence",
            json!({"media_type": "text/plain", "label": label, "blob": blob, "bytes": text.len()}),
        )?;
        let sha256 = crate::sha256_hex(&record);
        crate::fsio::write_if_changed(&directory.join(format!("{sha256}.json")), &record)?;
        if prune_due(&directory, text.len()) {
            prune_rotating(&directory, BLOB_TOTAL_BYTES)?;
        }
        Ok(crate::resource_data::ResourceRef {
            reference: sha256.clone(),
            sha256,
        })
    }
}

#[cfg(test)]
#[path = "blob_store_tests.rs"]
mod tests;
