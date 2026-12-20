//! `cfrg forwards render` on the golden input: the three files must equal the golden files byte for byte.

use std::{fs, path::PathBuf, process::Command};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/it/fixtures/forwards")
}

fn render(names: &std::path::Path, out: &std::path::Path) -> std::process::Output {
    render_with_config(names, out, &fixtures().join("forwards.json"))
}

fn render_with_config(
    names: &std::path::Path,
    out: &std::path::Path,
    config: &std::path::Path,
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cfrg"))
        .args(["forwards", "render", "--names"])
        .arg(names)
        .arg("--config")
        .arg(config)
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
fn an_empty_moved_table_renders_the_golden_files() {
    let names = tempfile::tempdir().unwrap();
    for file in ["families.tsv", "pieces.tsv", "forge.tsv"] {
        fs::copy(fixtures().join("names").join(file), names.path().join(file)).unwrap();
    }
    fs::write(
        names.path().join("moved.tsv"),
        "former\torg\trepository\tpath\tdate\n",
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let result = render(names.path(), out.path());
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    for file in ["forwards.conf", "certificates.yaml", "names.json"] {
        let golden = fs::read(fixtures().join("golden").join(file)).unwrap();
        let made = fs::read(out.path().join(file)).unwrap();
        assert!(made == golden, "{file} differs from the golden file");
    }
}

#[test]
fn a_moved_name_leads_to_the_new_home() {
    let out = tempfile::tempdir().unwrap();
    let result = render_with_config(
        &fixtures().join("names-moved"),
        out.path(),
        &fixtures().join("forwards-moved.json"),
    );
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    for file in ["forwards.conf", "certificates.yaml", "names.json"] {
        let golden = fs::read(fixtures().join("golden-moved").join(file)).unwrap();
        let made = fs::read(out.path().join(file)).unwrap();
        assert!(made == golden, "{file} differs from the moved golden file");
    }
    let conf = String::from_utf8(fs::read(out.path().join("forwards.conf")).unwrap()).unwrap();
    let summary = String::from_utf8(fs::read(out.path().join("names.json")).unwrap()).unwrap();
    // the moved former keeps every generated name: its repository forms in all family forms, and its flat name
    for name in ["catn.cat", "catn.cbx", "catn.tools"] {
        assert!(
            conf.contains(&format!(
                "\"~^git\\|[^|]+\\|\\|{}$\" \"https://forge.example.org/acme-docs/cdoa/src/branch/main/tools/manual\";",
                name.replace('.', "\\.")
            )),
            "git to the folder for {name}"
        );
        let esc = name.replace('.', "\\.");
        for (service, suffix) in [
            ("issues", "/issues"),
            ("prs", "/pulls"),
            ("milestones", "/milestones"),
        ] {
            assert!(
                conf.contains(&format!(
                    "\"~^{service}\\|[^|]+\\|\\|{esc}$\" \"https://forge.example.org/acme-docs/cdoa{suffix}\";"
                )),
                "{service} to the new repository for {name}"
            );
        }
    }
    for (service, page) in [
        ("wiki", "/wiki"),
        ("releases", "/releases"),
        ("packages", "/packages"),
    ] {
        assert!(
            conf.contains(&format!(
                "\"~^{service}\\|catn$\" \"https://forge.example.org/acme-docs/cdoa{page}\";"
            )),
            "{service} to the new repository's page"
        );
    }
    assert!(
        conf.contains("\"~^knowledge\\|catn$\" \"https://forge.example.org/acme-docs/cdoa\";"),
        "knowledge to the new repository"
    );
    // the name is kept everywhere, and every other forward is unchanged (the golden-moved set above)
    for kept in ["\"catn.cat\"", "\"catn\""] {
        assert!(conf.contains(kept), "{kept} is kept");
    }
    assert!(
        summary.contains("\"moved\": [\n    {\n      \"former\": \"catn\""),
        "names.json lists the moved name"
    );
    // the family level is unchanged (a family is not a tool)
    assert!(
        conf.contains(
            "\"~^git\\|\\|(?<fwd_o_git>[^|]+)\\|\" \"https://forge.example.org/$fwd_o_git\";"
        ),
        "the family level keeps its page"
    );
}

#[test]
fn a_moved_row_the_render_does_not_know_is_refused() {
    let names = tempfile::tempdir().unwrap();
    fs::write(
        names.path().join("families.tsv"),
        "key\torganisation\tword\ncat\tacme-tools\ttools\n",
    )
    .unwrap();
    fs::write(
        names.path().join("pieces.tsv"),
        "key\tletter\trepository\tword\n",
    )
    .unwrap();
    fs::write(
        names.path().join("forge.tsv"),
        "org\tname\nacme-tools\tcatn\nacme-tools\tcatw\n",
    )
    .unwrap();
    let cases: [(&str, &str); 4] = [
        (
            "ghost\tacme-tools\tcatw\ttools/x\t2026-12-20\n",
            "moved.tsv: ghost -> acme-tools/catw/tools/x: ghost is no name the render knows",
        ),
        (
            "catn\tacme-tools\tmissing\ttools/x\t2026-12-20\n",
            "moved.tsv: catn -> acme-tools/missing/tools/x: acme-tools/missing is no repository on the forge",
        ),
        (
            "catn\tacme-tools\tcatw\ttools/x\t2026-12-20\ncatn\tacme-tools\tcatw\ttools/y\t2026-12-20\n",
            "moved.tsv: catn -> acme-tools/catw/tools/y: catn is listed twice",
        ),
        (
            "catn\tacme-tools\tcatw\t\t2026-12-20\n",
            "moved.tsv: catn -> acme-tools/catw/: the path is empty",
        ),
    ];
    for (rows, problem) in cases {
        fs::write(
            names.path().join("moved.tsv"),
            format!("former\torg\trepository\tpath\tdate\n{rows}"),
        )
        .unwrap();
        let out = tempfile::tempdir().unwrap();
        let target = out.path().join("fresh");
        let result = render(names.path(), &target);
        assert_eq!(result.status.code(), Some(1), "{problem}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains(problem),
            "stderr {stderr:?} names the row {problem:?}"
        );
        assert!(!target.exists(), "nothing is written for {problem}");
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
