use super::*;
use term_core::SpawnOptions;

    fn env_of(o: &SpawnOptions, key: &str) -> Option<String> {
        o.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    /// 8B: the shell of a tab learns which tab it is, so a `selachi-agent run` started in it hangs
    /// from that tab in the map (the harness reads `SELACHI_PARENT_TAB`).
    #[test]
    fn a_tab_shell_gets_its_tab_id_and_the_ask_permission() {
        let o = spawn_options(Vec::new(), None, Some(4_294_967_297));
        assert_eq!(
            env_of(&o, "SELACHI_PARENT_TAB").as_deref(),
            Some("4294967297")
        );
        assert_eq!(
            env_of(&o, "SELACHI_PARENT_PERMISSION").as_deref(),
            Some("ask")
        );
        // the app's own variables stay, and a stale parent from the environment is replaced
        let o = spawn_options(
            vec![
                ("FOO".into(), "1".into()),
                ("SELACHI_PARENT_TAB".into(), "stale".into()),
            ],
            Some(7),
            Some(9),
        );
        assert_eq!(env_of(&o, "FOO").as_deref(), Some("1"));
        assert_eq!(env_of(&o, "SELACHI_PARENT_TAB").as_deref(), Some("9"));
        assert_eq!(o.job, Some(7));
        // a view without a tab (examples) exports nothing
        let o = spawn_options(Vec::new(), None, None);
        assert!(env_of(&o, "SELACHI_PARENT_TAB").is_none());
    }
