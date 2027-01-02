#![cfg(windows)]

#[test]
fn mods_see_one_spelling_of_the_working_folder() {
    let temp = tempfile::tempdir().unwrap();
    let folder = codex_omd::canonical(temp.path())
        .unwrap()
        .join("Mixed Größe");
    std::fs::create_dir(&folder).unwrap();
    let link = folder.with_file_name("link");
    let made = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .args([&link, &folder])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let other_case = folder.with_file_name("mIXED gRößE");
    let missing = folder.with_file_name("missing");

    for path in [&other_case, &link] {
        assert_eq!(&codex_omd::working_folder(path.clone()), path);
    }
    unsafe { std::env::set_var("OMD_MODE", "omd") };
    for path in [&other_case, &link] {
        assert_eq!(codex_omd::working_folder(path.clone()), folder);
    }
    assert_eq!(codex_omd::working_folder(missing.clone()), missing);
}
