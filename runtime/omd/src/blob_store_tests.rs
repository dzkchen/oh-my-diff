use super::*;
use crate::resource_data::ResourceBinding;

fn binding() -> ResourceBinding {
    ResourceBinding {
        repository: "a".repeat(64),
        owner: "mod_a".into(),
        thread: "thread_1".into(),
        generation: 1,
        source_sha256: "b".repeat(64),
    }
}

fn with_store(test: impl FnOnce(&ResourceStore)) {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::canonical(dir.path()).unwrap();
    let binding = binding();
    test(&ResourceStore {
        root: &root,
        binding: &binding,
    });
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

#[test]
fn blobs_are_content_addressed_and_verified() {
    with_store(|store| {
        let digest = store.put_blob(b"hello").unwrap();
        assert_eq!(digest, crate::sha256_hex(b"hello"));
        assert_eq!(store.put_blob(b"hello").unwrap(), digest);
        assert_eq!(store.blob(&digest).unwrap(), b"hello");
        fs::write(store.blob_path(&digest).unwrap(), b"tampered").unwrap();
        assert_eq!(
            store.blob(&digest).unwrap_err().to_string(),
            "blob_integrity_failed"
        );
        assert!(store.blob("../x").is_err());
        assert!(store.blob(&"c".repeat(64)).is_err());
        assert!(store.put_blob(&vec![0; BLOB_BYTES + 1]).is_err());
    });
}

#[test]
fn text_evidence_repairs_a_truncated_rotating_blob() {
    with_store(|store| {
        let digest = crate::sha256_hex(b"hello");
        let path = store
            .rotating_directory()
            .unwrap()
            .join(format!("{digest}.bin"));
        fs::write(&path, b"he").unwrap();
        store.text_evidence("log", "hello").unwrap();
        assert_eq!(store.blob(&digest).unwrap(), b"hello");
    });
}

#[test]
fn rotating_evidence_is_bounded_by_total_bytes() {
    with_store(|store| {
        let directory = store.rotating_directory().unwrap();
        let orphan = directory.join(format!("{}.bin", "d".repeat(64)));
        fs::write(&orphan, [0; 30]).unwrap();
        fs::File::options()
            .write(true)
            .open(&orphan)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - 2 * ORPHAN_GRACE)
            .unwrap();
        let fresh = directory.join(format!("{}.bin", "e".repeat(64)));
        fs::write(&fresh, [0; 1]).unwrap();
        let references = [("1", "b"), ("2", "a"), ("3", "b"), ("4", "c")].map(|(label, letter)| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            store
                .text_evidence(label, &letter.repeat(10))
                .unwrap()
                .reference
        });
        prune_rotating(&directory, 26).unwrap();
        let kept = |letter: &str| {
            directory.join(format!(
                "{}.bin",
                crate::sha256_hex(letter.repeat(10).as_bytes())
            ))
        };
        assert!(!orphan.exists() && fresh.exists() && !kept("a").exists());
        assert!(kept("b").exists() && kept("c").exists());
        assert!(!directory.join(format!("{}.json", references[0])).exists());
        assert!(directory.join(format!("{}.json", references[2])).exists());
    });
}

#[test]
fn put_blob_repairs_a_truncated_blob() {
    with_store(|store| {
        let digest = crate::sha256_hex(b"hello");
        let directory = store.blob_directory().unwrap();
        assert_eq!(store.put_blob(b"hello").unwrap(), digest);
        fs::write(directory.join(format!("{digest}.bin")), b"he").unwrap();
        assert_eq!(store.put_blob(b"hello").unwrap(), digest);
        assert_eq!(store.blob(&digest).unwrap(), b"hello");
    });
}

#[test]
fn unsettled_orphans_never_evict_records() {
    with_store(|store| {
        let directory = store.rotating_directory().unwrap();
        let references = ["a", "b", "c"].map(|letter| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            store
                .text_evidence(letter, &letter.repeat(10))
                .unwrap()
                .reference
        });
        fs::write(directory.join(format!("{}.bin", "f".repeat(64))), [0; 100]).unwrap();
        prune_rotating(&directory, 40).unwrap();
        for reference in references {
            assert!(directory.join(format!("{reference}.json")).exists());
        }
    });
}

#[test]
fn a_process_sweeps_a_directory_first_then_every_sixteen_writes_or_large_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let due = |bytes| prune_due(directory.path(), bytes);
    assert!(due(1));
    assert_eq!(
        (0..16).map(|_| due(1)).collect::<Vec<_>>(),
        [vec![false; 15], vec![true]].concat()
    );
    assert!(due(BLOB_TOTAL_BYTES as usize / 16));
}

#[test]
fn svg_evidence_is_gated() {
    with_store(|store| {
        let record = |svg: &str| {
            store
                .evidence_record(
                    json!({"media_type": "image/svg+xml", "base64": STANDARD.encode(svg)}),
                )
                .map_err(|error| error.to_string())
        };
        let svg = r##"<?xml version="1.0"?><!-- c --><svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><style><![CDATA[.a{fill:url(#g)}]]></style><rect id="r" style="fill: url('#g')"/><use xlink:href="#r"/><image href="data:image/png;base64,iVBO"/></svg>"##;
        assert_eq!(
            record(svg).unwrap()["bytes"].as_u64(),
            Some(svg.len() as u64)
        );
        for (svg, reason) in [
            ("<svg><script>x</script></svg>", "svg_element_forbidden"),
            ("<svg><foreignObject/></svg>", "svg_element_forbidden"),
            (r#"<svg onload="x()"/>"#, "svg_event_handler"),
            (
                r#"<svg><img xmlns="http://www.w3.org/1999/xhtml"/></svg>"#,
                "svg_element_forbidden",
            ),
            (
                r#"<svg xmlns="http://www.w3.org/1999/xhtml"/>"#,
                "svg_element_forbidden",
            ),
            (
                r#"<svg xmlns:h="http://www.w3.org/1999/xhtml"><h:a/></svg>"#,
                "svg_element_forbidden",
            ),
            (
                r#"<svg><animate attributeName="OnClick" to="x()"/></svg>"#,
                "svg_event_handler",
            ),
            (
                r#"<svg><image src="x.png"/></svg>"#,
                "svg_attribute_forbidden",
            ),
            (r#"<svg><a ping="//e"/></svg>"#, "svg_attribute_forbidden"),
            (
                r#"<svg><use href="http://e/x.svg#a"/></svg>"#,
                "svg_href_external",
            ),
            (
                r#"<svg><a xlink:href="&#106;avascript:x"/></svg>"#,
                "svg_href_external",
            ),
            (
                r##"<svg><set attributeName="xlink:href" to="#a"/></svg>"##,
                "svg_href_external",
            ),
            (
                r#"<svg><rect fill="url(http://e/p)"/></svg>"#,
                "svg_url_external",
            ),
            (
                r#"<svg><rect style="fill:-WebKit-Image-Set(&quot;x&quot; 1x)"/></svg>"#,
                "svg_url_external",
            ),
            (
                r#"<svg><rect style="fill:image-set(&#39;x&#39; 1x)"/></svg>"#,
                "svg_url_external",
            ),
            (
                "<svg><style>@FONT-FACE{font-family:f}</style></svg>",
                "svg_url_external",
            ),
            (
                "<svg><style><![CDATA[a{b:sr]]><!---->c(x)}</style></svg>",
                "svg_url_external",
            ),
            (
                "<svg><style>a{b:ur<!---->l(//e)}</style></svg>",
                "svg_url_external",
            ),
            ("<svg><style>a{b:url(//e)}", "svg_malformed"),
            ("<!DOCTYPE svg><svg/>", "svg_doctype"),
            (
                r#"<svg><?xml-stylesheet href="x"?></svg>"#,
                "svg_processing_instruction",
            ),
            ("<html><svg/></html>", "svg_root_not_svg"),
            ("<!-- only -->", "svg_root_missing"),
        ] {
            assert_eq!(
                record(svg).unwrap_err(),
                format!("evidence_record_invalid: {reason}"),
                "{svg}"
            );
        }
        let large = format!("<svg>{}</svg>", " ".repeat(SVG_BYTES));
        assert_eq!(
            record(&large).unwrap_err(),
            "evidence_record_invalid: svg_too_large"
        );
    });
}

#[test]
fn package_imports_survive_config_and_thread_changes_but_keep_owner_source_and_repository() {
    with_store(|store| {
        let mut package = store.binding.clone();
        package.thread = "package".into();
        package.generation = 0;
        let imported = ResourceStore {
            root: store.root,
            binding: &package,
        };
        let reference = imported
            .save(
                "evidence",
                imported
                    .evidence_record(
                        json!({"media_type":"image/png","base64":STANDARD.encode(PNG)}),
                    )
                    .unwrap(),
            )
            .unwrap();
        let mut next = store.binding.clone();
        next.generation += 1;
        next.thread = "thread_2".into();
        assert!(
            ResourceStore {
                root: store.root,
                binding: &next
            }
            .load(&reference, "evidence")
            .is_ok()
        );
        for changed in ["owner", "source", "repository"] {
            let mut other = next.clone();
            match changed {
                "owner" => other.owner = "mod_b".into(),
                "source" => other.source_sha256 = "c".repeat(64),
                _ => other.repository = "d".repeat(64),
            };
            assert!(
                ResourceStore {
                    root: store.root,
                    binding: &other
                }
                .load(&reference, "evidence")
                .is_err()
            );
        }
        let record = imported.load(&reference, "evidence").unwrap();
        fs::write(
            imported
                .blob_path(record["blob"].as_str().unwrap())
                .unwrap(),
            b"changed",
        )
        .unwrap();
        assert!(imported.blob(record["blob"].as_str().unwrap()).is_err());
    });
}

#[test]
fn a_full_store_evicts_its_oldest_thread_records_and_unheld_blobs() {
    with_store(|store| {
        let directory = store.directory().unwrap();
        let blobs = store.blob_directory().unwrap();
        let settled = std::time::SystemTime::now() - 2 * ORPHAN_GRACE;
        let age = |path: &std::path::Path, seconds: u64| {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(settled - std::time::Duration::from_secs(seconds))
                .unwrap()
        };
        let (dropped, held) = (
            store.put_blob(b"dropped").unwrap(),
            store.put_blob(b"held").unwrap(),
        );
        let mut package = store.binding.clone();
        package.thread = "package".into();
        package.generation = 0;
        let imported = ResourceStore {
            root: store.root,
            binding: &package,
        };
        let import = imported.save("evidence", json!({"blob": held})).unwrap();
        let oldest = store.save("evidence", json!({"blob": dropped})).unwrap();
        for reference in [&import, &oldest] {
            age(
                &directory.join(format!("{}.json", reference.reference)),
                5000,
            );
        }
        for index in 0..1022 {
            let path = directory.join(format!(
                "{}.json",
                crate::sha256_hex([index as u8, (index >> 8) as u8])
            ));
            fs::write(&path, b"{}").unwrap();
            age(&path, 2000 - index);
        }
        for digest in [&dropped, &held] {
            age(&blobs.join(format!("{digest}.bin")), 0);
        }
        let newest = store.save("turn", json!({"text": "new"})).unwrap();
        let records = fs::read_dir(&directory)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "json")
            })
            .count();
        assert_eq!(records, 767);
        assert!(store.load(&newest, "turn").is_ok());
        assert!(store.load(&oldest, "evidence").is_err());
        assert!(imported.load(&import, "evidence").is_ok());
        assert!(store.blob(&held).is_ok() && store.blob(&dropped).is_err());
    });
}

#[test]
fn package_records_never_make_one_write_evict_every_thread_record() {
    with_store(|store| {
        let directory = store.directory().unwrap();
        let record = |index: usize, body: &[u8]| {
            let path = directory.join(format!(
                "{}.json",
                crate::sha256_hex([index as u8, (index >> 8) as u8])
            ));
            fs::write(&path, body).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(5000))
                .unwrap();
        };
        for index in 0..800 {
            record(index, br#"{"binding":{"thread":"package","generation":0}}"#);
        }
        for index in 800..1024 {
            record(index, b"{}");
        }
        store.save("turn", json!({"text": "new"})).unwrap();
        let threads = fs::read_dir(&directory)
            .unwrap()
            .filter_map(|entry| fs::read(entry.unwrap().path()).ok())
            .filter(|bytes| bytes.as_slice() == b"{}")
            .count();
        assert_eq!(threads, 168);
    });
}

#[test]
fn a_reused_record_is_the_newest() {
    with_store(|store| {
        let reference = store.save("turn", json!({"text": "same"})).unwrap();
        let path = store
            .directory()
            .unwrap()
            .join(format!("{}.json", reference.reference));
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(5000);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        store.save("turn", json!({"text": "same"})).unwrap();
        assert!(fs::metadata(&path).unwrap().modified().unwrap() > old);
    });
}

#[test]
fn a_save_waits_for_a_concurrent_writer() {
    with_store(|store| {
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(store.directory().unwrap().join(".resources.lock"))
            .unwrap();
        lock.lock().unwrap();
        let budgeted =
            crate::resource_data::within_lock_budget(std::time::Duration::from_millis(50), || {
                store.save("turn", json!({}))
            });
        assert_eq!(budgeted.unwrap_err().to_string(), "resource_store_busy");
        std::thread::scope(|scope| {
            let saving = scope.spawn(|| store.save("turn", json!({})));
            std::thread::sleep(std::time::Duration::from_millis(100));
            lock.unlock().unwrap();
            assert!(saving.join().unwrap().is_ok());
        });
    });
}

#[test]
fn blob_pages_split_the_lossy_text_on_character_boundaries() {
    with_store(|store| {
        for bytes in ["héllo wörld ✓".as_bytes(), b"ab\xffcd\xe2\x9c"] {
            let blob = store.put_blob(bytes).unwrap();
            let reference = store.save("evidence", json!({"blob": blob})).unwrap();
            let text = String::from_utf8_lossy(bytes);
            for _ in 0..2 {
                let (mut read, mut cursor) = (String::new(), 0);
                loop {
                    let page = store.page(&reference, "evidence", cursor, 3).unwrap();
                    assert_eq!(page["bytes"], text.len());
                    read.push_str(page["text"].as_str().unwrap());
                    match page["cursor"].as_u64() {
                        Some(next) => cursor = next as usize,
                        None => break,
                    }
                }
                assert_eq!(read, text);
            }
            let error = |cursor, max_bytes| {
                store
                    .page(&reference, "evidence", cursor, max_bytes)
                    .unwrap_err()
                    .to_string()
            };
            assert_eq!(error(text.len() + 1, 3), "resource_cursor_invalid");
            if text.starts_with('h') {
                assert_eq!(error(2, 3), "resource_cursor_invalid");
                assert_eq!(error(1, 1), "resource_page_too_small");
            }
            fs::write(store.blob_path(&blob).unwrap(), b"changed").unwrap();
            assert!(store.page(&reference, "evidence", 0, 3).is_err());
        }
    });
}
