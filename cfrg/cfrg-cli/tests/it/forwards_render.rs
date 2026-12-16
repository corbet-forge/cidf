//! `cfrg forwards render` on the golden input: the three files must equal the golden files byte for byte.

use std::{fs, path::PathBuf, process::Command};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/it/fixtures/forwards")
}

fn render(names: &std::path::Path, out: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cfrg"))
        .args(["forwards", "render", "--names"])
        .arg(names)
        .arg("--config")
        .arg(fixtures().join("forwards.json"))
        .arg("--out")
        .arg(out)
        .output()
        .unwrap()
}

#[test]
fn the_golden_input_renders_the_golden_files() {
    let out = tempfile::tempdir().unwrap();
    let result = render(&fixtures().join("names"), out.path());
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    for file in ["forwards.conf", "certificates.yaml", "names.json"] {
        let golden = fs::read(fixtures().join("golden").join(file)).unwrap();
        let made = fs::read(out.path().join(file)).unwrap();
        assert!(made == golden, "{file} differs from the golden file");
    }
}

#[test]
fn a_refused_set_exits_one_and_writes_nothing() {
    let names = tempfile::tempdir().unwrap();
    fs::write(
        names.path().join("families.tsv"),
        "key\torganisation\tword\nx\tghost\t\n",
    )
    .unwrap();
    fs::write(
        names.path().join("pieces.tsv"),
        "key\tletter\trepository\tword\n",
    )
    .unwrap();
    fs::write(names.path().join("forge.tsv"), "org\tname\none\ta\n").unwrap();
    let out = tempfile::tempdir().unwrap();
    let target = out.path().join("fresh");
    let result = render(names.path(), &target);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&result.stderr),
        "forwards: the set is refused:\nfamily x: its organisation ghost has no repository on the forge\n"
    );
    assert!(!target.exists());
}
