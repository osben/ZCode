use super::*;

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn only_read_commands_are_guarded() {
    for name in [
        "status",
        "diff",
        "diff-files",
        "diff-index",
        "diff-tree",
        "show",
        "log",
    ] {
        assert!(is_guarded(&[name, "-x"]), "{name}");
        assert!(
            is_guarded(&["-c", "a=b", "--no-optional-locks", name]),
            "{name}"
        );
    }
    for name in ["commit", "checkout", "add", "config", "worktree", "branch"] {
        assert!(!is_guarded(&[name]), "{name}");
    }
    assert!(!is_guarded(&[]));
}

#[test]
fn driver_names_come_from_nul_separated_keys() {
    assert_eq!(
        parse_driver_names("filter.evil.clean\0filter.evil.smudge\0filter.a.b.process\0"),
        Some(vec!["evil".to_owned(), "a.b".to_owned()])
    );
    assert_eq!(parse_driver_names(""), Some(Vec::new()));
    assert_eq!(parse_driver_names("core.editor\0"), None);
}

#[test]
fn env_entries_on_new_git_and_arguments_on_old_git() {
    let names = vec!["evil".to_owned()];
    let modern = build_injection(&names, parse_version("git version 2.31.0")).unwrap();
    assert!(modern.config_args.is_empty());
    assert_eq!(modern.env_entries.len(), 4);
    assert_eq!(modern.env_entries[0].0, "filter.evil.clean");
    let old = build_injection(&names, parse_version("git version 2.30.9")).unwrap();
    assert!(old.env_entries.is_empty());
    assert_eq!(old.config_args[..2], ["-c", "filter.evil.clean="]);
    let odd = vec!["a=b".to_owned()];
    assert!(build_injection(&odd, Some((2, 30))).is_err());
    assert!(build_injection(&odd, Some((2, 40))).is_ok());
    // An unknown version is treated as old.
    assert!(
        build_injection(&names, None)
            .unwrap()
            .env_entries
            .is_empty()
    );
}

#[test]
fn merge_keeps_the_existing_config_entries() {
    let mut vars = env(&[
        ("PATH", "/bin"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "core.x"),
        ("GIT_CONFIG_VALUE_0", "1"),
    ]);
    merge_config_env(
        &mut vars,
        &[("filter.evil.clean".to_owned(), String::new())],
    );
    assert_eq!(
        vars,
        env(&[
            ("PATH", "/bin"),
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "core.x"),
            ("GIT_CONFIG_VALUE_0", "1"),
            ("GIT_CONFIG_KEY_1", "filter.evil.clean"),
            ("GIT_CONFIG_VALUE_1", ""),
        ])
    );
}
