    use super::*;
    use crate::config::{Config, GitConfig, WorktreeLocation, DEFAULT_PLUGIN_INDEX_URL, TEMPLATE};
    use std::path::{Path, PathBuf};

    #[test]
    fn defaults_roundtrip() {
        let c = LayoutConfig::default();
        assert_eq!(c.preset, PresetId::Builtin(BuiltinPreset::Terminal));
        assert_eq!(
            c.resolve(),
            ResolvedLayout::builtin(BuiltinPreset::Terminal)
        );
        assert_eq!(
            ResolvedLayout::default(),
            ResolvedLayout::builtin(BuiltinPreset::Terminal)
        );
        assert!(c.warnings().is_empty());
        let text = toml::to_string(&Config::default()).unwrap();
        assert_eq!(Config::parse(&text).unwrap().config, Config::default());
        // An empty/absent [layout] gives the defaults too.
        assert_eq!(Config::parse("[layout]").unwrap().config.layout, c);
    }

    #[test]
    fn builtin_presets_are_valid_and_resolve_as_specified() {
        use SidebarSection as S;
        for b in BuiltinPreset::ALL {
            let mut l = ResolvedLayout::builtin(b);
            assert!(l.normalize().is_empty(), "{b:?} needs no correction");
            let c = LayoutConfig {
                preset: b.into(),
                ..Default::default()
            };
            assert_eq!(c.resolve(), l);
            assert_eq!(ResolvedLayout::preset(&b.into()), l);
        }
        let t = ResolvedLayout::builtin(BuiltinPreset::Terminal);
        assert_eq!(t.tabs_position, TabsPosition::Top);
        assert_eq!(t.sidebar.side, SidebarSide::Hidden);
        assert_eq!(t.rail, RailVisibility::Visible);
        assert_eq!(t.right_panel, None);

        let e = ResolvedLayout::builtin(BuiltinPreset::Espacios);
        assert_eq!(e.tabs_position, TabsPosition::Sidebar);
        assert_eq!(e.sidebar.side, SidebarSide::Left);
        assert_eq!(e.sidebar.sections, vec![S::Spaces, S::Projects, S::Agents]);
        assert_eq!(e.splits, Splits::TwoVertical);

        let o = ResolvedLayout::builtin(BuiltinPreset::Orquestador);
        assert_eq!(o.tabs_position, TabsPosition::Sidebar);
        assert_eq!(
            o.sidebar.sections,
            vec![S::Projects, S::Worktrees, S::Agents]
        );
        assert_eq!(o.bottom_bar, BottomBar::Full);
        assert_eq!(o.splits, Splits::OneAndTwoStacked);
        assert_eq!(o.density, Density::Compact);

        let c = ResolvedLayout::builtin(BuiltinPreset::Chat);
        assert_eq!(c.sidebar.group_by, GroupBy::Status);
        assert_eq!(c.sidebar.sections[0], S::Threads);
        assert_eq!(c.right_panel, Some(PanelId::new("context")));
        assert_eq!(c.rail, RailVisibility::Hidden);

        let z = ResolvedLayout::builtin(BuiltinPreset::Zen);
        assert!(z.zen);
        assert_eq!(z.sidebar.side, SidebarSide::Hidden);
        assert_eq!(z.rail, RailVisibility::Hidden);
        assert_eq!(z.bottom_bar, BottomBar::Hidden);
        assert_eq!(z.tabs_position, TabsPosition::Top);
    }

    #[test]
    fn espacios_lists_its_tabs_once_in_the_sidebar() {
        let e = ResolvedLayout::builtin(BuiltinPreset::Espacios);
        assert!(
            !e.tabs_also_top,
            "«Pestañas arriba también» is off by default"
        );
        assert!(
            !e.tab_strip_shown(true, false),
            "the sidebar is the only list of tabs"
        );
        let mut also = e;
        also.tabs_also_top = true;
        assert!(
            also.tab_strip_shown(true, false),
            "the option brings the strip back"
        );
        assert!(ResolvedLayout::builtin(BuiltinPreset::Terminal).tab_strip_shown(false, false));
        // The nested tabs of the unified sidebar are already in the rows: no copy on top, even
        // with tabs_position = top (the sidebar paints them whatever the position says).
        let mut unified = ResolvedLayout::builtin(BuiltinPreset::EspaciosUnificados);
        unified.tabs_also_top = true;
        assert!(!unified.tab_strip_shown(true, false));
        unified.tabs_position = TabsPosition::Top;
        assert!(
            !unified.tab_strip_shown(true, false),
            "nested rows + top strip = duplicates"
        );
        // Narrow windows with the sidebar hidden keep the strip: the tabs must stay reachable.
        assert!(unified.tab_strip_shown(false, true));
        assert!(
            !unified.tab_strip_shown(true, true),
            "the visible sidebar already lists them"
        );
        for b in BuiltinPreset::ALL {
            assert!(!ResolvedLayout::builtin(b).tabs_also_top, "{b:?}");
        }
    }

    #[test]
    fn tabs_also_top_is_an_override_that_round_trips() {
        let base = ResolvedLayout::builtin(BuiltinPreset::Espacios);
        let mut target = base.clone();
        target.tabs_also_top = true;
        let o = LayoutOverrides::diff(&base, &target);
        assert_eq!(o.tabs_also_top, Some(true));
        let mut applied = base.clone();
        o.apply(&mut applied);
        assert_eq!(applied, target);
        assert!(LayoutOverrides::diff(&base, &base).is_empty());
    }

    #[test]
    fn preset_id_strings() {
        for b in BuiltinPreset::ALL {
            assert_eq!(PresetId::parse(b.id()), PresetId::Builtin(b));
            assert_eq!(
                PresetId::parse(&b.id().to_uppercase()),
                PresetId::Builtin(b)
            );
        }
        assert_eq!(
            PresetId::parse("Mi layout"),
            PresetId::Custom("Mi layout".into())
        );
        assert_eq!(PresetId::parse(""), PresetId::default());
        let c = Config::parse("[layout]\npreset = \"espacios\"")
            .unwrap()
            .config;
        assert_eq!(c.layout.preset, PresetId::Builtin(BuiltinPreset::Espacios));
        let text = toml::to_string(&c).unwrap();
        assert!(text.contains("preset = \"espacios\""), "{text}");
    }

    #[test]
    fn override_merge() {
        let text = r#"
[layout]
preset = "espacios"
[layout.overrides]
density = "compact"
right_panel = "git"
sidebar_translucency = 40
[layout.overrides.sidebar]
side = "right"
width_px = 320
"#;
        let p = Config::parse(text).unwrap();
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        let l = p.config.global_layout();
        let base = ResolvedLayout::builtin(BuiltinPreset::Espacios);
        assert_eq!(l.density, Density::Compact);
        assert_eq!(l.right_panel, Some(PanelId::new("git")));
        assert_eq!(l.sidebar_translucency, 40);
        assert_eq!(l.sidebar.side, SidebarSide::Right);
        assert_eq!(l.sidebar.width_px, 320);
        // Untouched fields keep the preset's values.
        assert_eq!(l.sidebar.sections, base.sidebar.sections);
        assert_eq!(l.sidebar.group_by, base.sidebar.group_by);
        assert_eq!(l.splits, base.splits);
        assert_eq!(l.tabs_position, base.tabs_position);

        // right_panel = "none" forces a preset's panel off.
        let c = Config::parse(
            "[layout]\npreset = \"chat\"\n[layout.overrides]\nright_panel = \"none\"",
        )
        .unwrap()
        .config;
        assert_eq!(c.global_layout().right_panel, None);
        // Open panel ids are accepted as they are (lowercased).
        let c = Config::parse("[layout.overrides]\nright_panel = \"Usage\"")
            .unwrap()
            .config;
        assert_eq!(c.global_layout().right_panel, Some(PanelId::new("usage")));
    }

    #[test]
    fn diff_and_set_resolved_roundtrip() {
        for b in BuiltinPreset::ALL {
            let mut cfg = LayoutConfig {
                preset: b.into(),
                ..Default::default()
            };
            assert!(cfg.overrides.is_empty());
            let mut target = ResolvedLayout::builtin(BuiltinPreset::Chat);
            target.density = Density::Compact;
            target.sidebar.width_px = 400;
            target.zen = false;
            target.splits = Splits::Grid2x2;
            target.right_panel = Some(PanelId::new("procs"));
            cfg.set_resolved(&target);
            assert_eq!(cfg.resolve(), target, "from {b:?}");
            // Back to the preset itself leaves no overrides.
            cfg.set_resolved(&ResolvedLayout::builtin(b));
            assert!(cfg.overrides.is_empty());
        }
    }

    #[test]
    fn invalid_combinations_are_corrected_with_warnings() {
        // tabs in sidebar without a sidebar -> sidebar left.
        let c = Config::parse("[layout.overrides]\ntabs_position = \"sidebar\"").unwrap();
        let l = c.config.global_layout();
        assert_eq!(l.sidebar.side, SidebarSide::Left);
        assert_eq!(l.tabs_position, TabsPosition::Sidebar);
        assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
        assert!(c.warnings[0].contains("tabs_position"));

        // rail hidden and no sidebar -> rail visible.
        let c = Config::parse("[layout.overrides]\nrail = \"hidden\"").unwrap();
        assert_eq!(c.config.global_layout().rail, RailVisibility::Visible);
        assert_eq!(c.warnings.len(), 1);

        // Both at once: sidebar forced left first, so the rail may stay hidden.
        let c = Config::parse("[layout.overrides]\ntabs_position = \"sidebar\"\nrail = \"hidden\"")
            .unwrap();
        let l = c.config.global_layout();
        assert_eq!(
            (l.sidebar.side, l.rail),
            (SidebarSide::Left, RailVisibility::Hidden)
        );

        // rail hidden is fine with a visible sidebar (no warning).
        let c = Config::parse(
            "[layout.overrides]\nrail = \"hidden\"\n[layout.overrides.sidebar]\nside = \"left\"",
        )
        .unwrap();
        assert!(c.warnings.is_empty());

        // Zen forces the chrome hidden and moves tabs out of the sidebar.
        let c = Config::parse(
            "[layout]\npreset = \"zen\"\n[layout.overrides]\ntabs_position = \"sidebar\"\nbottom_bar = \"full\"\n[layout.overrides.sidebar]\nside = \"left\"",
        )
        .unwrap();
        let l = c.config.global_layout();
        assert_eq!(l.sidebar.side, SidebarSide::Hidden);
        assert_eq!(l.bottom_bar, BottomBar::Hidden);
        assert_eq!(l.rail, RailVisibility::Hidden);
        assert_eq!(l.tabs_position, TabsPosition::Top);
        assert!(
            c.warnings.is_empty(),
            "zen enforcement is silent: {:?}",
            c.warnings
        );

        // zen = false lifts a zen preset's restrictions.
        let c = Config::parse(
            "[layout]\npreset = \"zen\"\n[layout.overrides]\nzen = false\nrail = \"visible\"\nbottom_bar = \"compact\"",
        )
        .unwrap();
        assert!(c.warnings.is_empty());
        assert!(!c.config.global_layout().zen);

        // Clamps, duplicates, empty sections, unknown preset: all non-fatal.
        let c = Config::parse(
            "[layout]\npreset = \"nope\"\n[layout.overrides]\nsidebar_translucency = 200\n[layout.overrides.sidebar]\nside = \"left\"\nwidth_px = 90\nsections = [\"agents\", \"agents\"]",
        )
        .unwrap();
        let l = c.config.global_layout();
        assert_eq!(l.sidebar.width_px, SIDEBAR_MIN_WIDTH);
        assert_eq!(l.sidebar_translucency, 100);
        assert_eq!(l.sidebar.sections, vec![SidebarSection::Agents]);
        assert_eq!(c.warnings.len(), 4, "{:?}", c.warnings);
        let c = Config::parse(
            "[layout.overrides.sidebar]\nside = \"left\"\nwidth_px = 900\nsections = []",
        )
        .unwrap();
        let l = c.config.global_layout();
        assert_eq!(l.sidebar.width_px, SIDEBAR_MAX_WIDTH);
        assert_eq!(l.sidebar.sections, vec![SidebarSection::Projects]);
        assert_eq!(c.warnings.len(), 2);

        // Corrected layouts are stable.
        for text in [
            "[layout.overrides]\ntabs_position = \"sidebar\"",
            "[layout.overrides]\nrail = \"hidden\"",
        ] {
            let mut l = Config::parse(text).unwrap().config.global_layout();
            assert!(l.normalize().is_empty());
        }
    }

    #[test]
    fn project_override_matching() {
        let text = r#"
[[layout.project_overrides]]
path = 'C:\Code'
[layout.project_overrides.overrides]
density = "compact"
breadcrumb = true

[[layout.project_overrides]]
path = "c:/code/APP/"
[layout.project_overrides.overrides]
density = "comfortable"
splits = "grid2x2"

[[layout.project_overrides]]
path = 'D:\Other'
[layout.project_overrides.overrides]
zen = true
"#;
        let cfg = Config::parse(text).unwrap().config;
        let g = cfg.global_layout();
        assert_eq!(g, ResolvedLayout::default());

        // Case-insensitive, either slash, trailing slash, verbatim prefix.
        for cwd in [
            r"C:\Code\App",
            r"c:\code\app\src\deep",
            r"C:/Code/App/",
            r"\\?\C:\CODE\app",
        ] {
            let l = cfg.layout_for(Path::new(cwd));
            assert_eq!(l.density, Density::Comfortable, "{cwd}");
            assert_eq!(l.splits, Splits::Grid2x2, "{cwd}");
            assert!(
                l.breadcrumb,
                "{cwd}: the less specific entry layers underneath"
            );
        }
        // Parent entry only.
        let l = cfg.layout_for(&PathBuf::from(r"C:\Code\Other\x"));
        assert_eq!(
            (l.density, l.breadcrumb, l.splits),
            (Density::Compact, true, Splits::Single)
        );
        // Component boundary: "App2" is not under "App", "Codex" is not under "Code".
        let l = cfg.layout_for(Path::new(r"C:\Code\App2"));
        assert_eq!(l.density, Density::Compact);
        assert_eq!(l.splits, Splits::Single);
        assert_eq!(cfg.layout_for(Path::new(r"C:\Codex")), g);
        // Another drive / unrelated path.
        assert_eq!(cfg.layout_for(Path::new(r"E:\Code\App")), g);
        assert!(cfg.layout_for(Path::new(r"D:\other\proj")).zen);
        // A bare drive root entry matches everything on that drive.
        let mut lc = LayoutConfig::default();
        lc.set_project_overrides(
            r"C:\",
            LayoutOverrides {
                density: Some(Density::Compact),
                ..Default::default()
            },
        );
        assert_eq!(
            lc.resolve_for(Path::new(r"C:\anything\x")).density,
            Density::Compact
        );
        assert_eq!(
            lc.resolve_for(Path::new(r"D:\x")).density,
            Density::Comfortable
        );
        // Empty overrides remove the entry.
        lc.set_project_overrides(r"c:/", LayoutOverrides::default());
        assert!(lc.project_overrides.is_empty());
    }

    #[test]
    fn project_override_warnings_only_when_the_project_causes_them() {
        let text = r#"
[[layout.project_overrides]]
path = 'C:\Code\x'
[layout.project_overrides.overrides]
rail = "hidden"

[[layout.project_overrides]]
path = ""
"#;
        let p = Config::parse(text).unwrap();
        assert_eq!(p.warnings.len(), 2, "{:?}", p.warnings);
        assert!(p
            .warnings
            .iter()
            .any(|w| w.contains("C:\\Code\\x") && w.contains("rail")));
        assert!(p.warnings.iter().any(|w| w.contains("empty path")));
        // The corrected rail is what the UI gets.
        assert_eq!(
            p.config.layout_for(Path::new(r"C:\Code\x")).rail,
            RailVisibility::Visible
        );
    }

    #[test]
    fn custom_preset_roundtrip_and_resolution() {
        let mut cfg = Config::default();
        let mut mine = ResolvedLayout::builtin(BuiltinPreset::Chat);
        mine.splits = Splits::TwoHorizontal;
        mine.sidebar.width_px = 333;
        mine.right_panel = Some(PanelId::new("viewer"));
        cfg.layout.save_custom_preset("  Mi Layout ", mine.clone());
        assert_eq!(cfg.layout.preset, PresetId::Custom("Mi Layout".into()));
        assert_eq!(cfg.global_layout(), mine);

        let text = toml::to_string(&cfg).unwrap();
        let back = Config::parse(&text).unwrap();
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        assert_eq!(back.config, cfg);
        assert_eq!(back.config.global_layout(), mine);

        // Hand-written, partial custom preset: missing fields use the defaults.
        let c = Config::parse(
            "[layout]\npreset = \"quick\"\n[[layout.custom_presets]]\nname = \"Quick\"\nsplits = \"grid2x2\"\ndensity = \"compact\"\n",
        )
        .unwrap()
        .config;
        let l = c.global_layout();
        assert_eq!((l.splits, l.density), (Splits::Grid2x2, Density::Compact));
        assert_eq!(l.tabs_position, TabsPosition::Top);

        // Replacing by name does not duplicate; overrides apply on top.
        cfg.layout
            .save_custom_preset("mi layout", ResolvedLayout::default());
        assert_eq!(cfg.layout.custom_presets.len(), 1);
        assert_eq!(cfg.global_layout(), ResolvedLayout::default());

        // Shadowed / nameless / duplicate customs are reported, not fatal.
        let c = Config::parse(
            "[[layout.custom_presets]]\nname = \"zen\"\n[[layout.custom_presets]]\nname = \"a\"\n[[layout.custom_presets]]\nname = \"A\"\n[[layout.custom_presets]]\ndensity = \"compact\"",
        )
        .unwrap();
        assert_eq!(c.warnings.len(), 3, "{:?}", c.warnings);
        // A custom named like a built-in never wins over it.
        let lc = LayoutConfig {
            preset: PresetId::parse("zen"),
            custom_presets: vec![CustomPreset {
                name: "zen".into(),
                layout: ResolvedLayout::default(),
            }],
            ..Default::default()
        };
        assert!(lc.resolve().zen);

        // Export / import a single preset.
        let p = CustomPreset {
            name: "Share me".into(),
            layout: mine,
        };
        assert_eq!(CustomPreset::import_toml(&p.export_toml()).unwrap(), p);
        assert!(CustomPreset::import_toml("density = \"compact\"").is_err());
    }

    #[test]
    fn template_layout_section_parses_to_defaults() {
        assert!(TEMPLATE.contains("[layout]"));
        let p = Config::parse(TEMPLATE).unwrap();
        // The only difference with the serde defaults is the preset of new installs.
        let expected = LayoutConfig {
            preset: BuiltinPreset::EspaciosUnificados.into(),
            ..LayoutConfig::default()
        };
        assert_eq!(p.config.layout, expected);
        for b in BuiltinPreset::ALL {
            assert!(
                TEMPLATE.contains(&format!("\"{}\"", b.id())),
                "template lists {b:?}"
            );
        }
        for key in [
            "tabs_position",
            "side",
            "width_px",
            "sections",
            "group_by",
            "rail",
            "right_panel",
            "bottom_bar",
            "splits",
            "density",
            "sidebar_translucency",
            "breadcrumb",
            "reduced_motion",
            "zen",
            "tabs_also_top",
        ] {
            assert!(
                TEMPLATE.contains(&format!("{key} =")),
                "template documents {key}"
            );
        }
    }

    #[test]
    fn set_layout_save_preserves_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = TEMPLATE
            .replace(
                "preset = \"espacios_unificados\"",
                "preset = \"espacios_unificados\" # mi preset",
            )
            .replace("mode = \"dark\"", "mode = \"dark\" # mi modo");
        std::fs::write(&path, format!("# cabecera propia\n{text}")).unwrap();
        let template_comment = TEMPLATE
            .lines()
            .find(|l| l.starts_with('#') && l.contains("orquestador"))
            .unwrap()
            .to_string();

        let mut cfg = Config::load_from(&path).unwrap().config;
        let mut layout = cfg.layout.clone();
        layout.select_preset(BuiltinPreset::Orquestador.into());
        let mut target = layout.resolve();
        target.density = Density::Comfortable;
        target.sidebar.width_px = 360;
        target.right_panel = Some(PanelId::new("git"));
        layout.set_resolved(&target);
        layout.set_project_overrides(
            r"C:\Code\App",
            LayoutOverrides {
                breadcrumb: Some(true),
                ..Default::default()
            },
        );
        cfg.set_layout(layout);
        cfg.save_to(&path).unwrap();

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# cabecera propia"), "{saved}");
        assert!(
            saved.contains("preset = \"orquestador\" # mi preset"),
            "{saved}"
        );
        assert!(saved.contains("mode = \"dark\" # mi modo"), "{saved}");
        assert!(saved.contains(&template_comment), "{saved}");
        assert!(saved.contains("# Selachi configuration"));
        let back = Config::load_from(&path).unwrap();
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        assert_eq!(back.config, cfg);
        assert_eq!(back.config.global_layout().sidebar.width_px, 360);
        assert!(
            back.config
                .layout_for(Path::new(r"c:\code\app\x"))
                .breadcrumb
        );
        assert!(!back.config.global_layout().breadcrumb);

        // Clearing overrides removes the stale keys from the file (no ghost values).
        let mut cleared = cfg.clone();
        cleared.layout.select_preset(BuiltinPreset::Zen.into());
        cleared
            .layout
            .set_project_overrides(r"C:\Code\App", LayoutOverrides::default());
        cleared.save_to(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("width_px = 360"), "{saved}");
        assert!(!saved.contains("\nbreadcrumb = true"), "{saved}");
        assert!(
            !saved.contains("[[layout.project_overrides]]\npath"),
            "{saved}"
        );
        assert!(saved.contains("# cabecera propia"));
        assert_eq!(Config::parse(&saved).unwrap().config, cleared);

        // Partial sidebar override shrinking does not leave ghost keys either.
        let mut a = cleared.clone();
        a.layout.overrides.sidebar = Some(SidebarOverrides {
            side: Some(SidebarSide::Left),
            width_px: Some(300),
            ..Default::default()
        });
        a.save_to(&path).unwrap();
        a.layout.overrides.sidebar = Some(SidebarOverrides {
            side: Some(SidebarSide::Right),
            ..Default::default()
        });
        a.save_to(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("width_px = 300"), "{saved}");
        assert_eq!(Config::parse(&saved).unwrap().config, a);
    }

    #[test]
    fn layout_changed_detects_only_layout_edits() {
        let a = Config::default();
        let mut b = a.clone();
        assert!(!layout_changed(&a, &b));
        b.appearance.accent = "#112233".into();
        b.terminal.scrollback = 5;
        assert!(!layout_changed(&a, &b));
        b.layout.overrides.density = Some(Density::Compact);
        assert!(layout_changed(&a, &b));
        let mut c = a.clone();
        c.layout.set_project_overrides(
            r"C:\x",
            LayoutOverrides {
                zen: Some(true),
                ..Default::default()
            },
        );
        assert!(layout_changed(&a, &c));
    }

    // ----- wireframe -----

    const EPS: f32 = 1e-3;

    fn check_tiling(name: &str, rects: &[WireRect]) {
        let mut area = 0.0;
        for r in rects {
            assert!(r.w > EPS && r.h > EPS, "{name}: empty rect {r:?}");
            assert!(r.x >= -EPS && r.y >= -EPS, "{name}: {r:?} out of bounds");
            assert!(
                r.x + r.w <= 100.0 + EPS && r.y + r.h <= 100.0 + EPS,
                "{name}: {r:?} out of bounds"
            );
            area += r.w * r.h;
        }
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let ox = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
                let oy = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
                assert!(ox <= EPS || oy <= EPS, "{name}: {a:?} overlaps {b:?}");
            }
        }
        assert!(
            (area - 10_000.0).abs() < 1.0,
            "{name}: zones cover {area}, not the whole square"
        );
    }

    fn count(rects: &[WireRect], z: Zone) -> usize {
        rects.iter().filter(|r| r.zone == z).count()
    }

    #[test]
    fn wireframe_every_preset_tiles_the_square() {
        for b in BuiltinPreset::ALL {
            let l = ResolvedLayout::builtin(b);
            let rects = wireframe(&l);
            check_tiling(b.id(), &rects);
            assert_eq!(rects, l.wireframe());
        }
    }

    #[test]
    fn wireframe_zones_per_preset() {
        let w = |b| wireframe(&ResolvedLayout::builtin(b));
        let t = w(BuiltinPreset::Terminal);
        assert_eq!(
            (
                count(&t, Zone::Rail),
                count(&t, Zone::Sidebar),
                count(&t, Zone::Tabs),
                count(&t, Zone::Main),
                count(&t, Zone::Right),
                count(&t, Zone::Status)
            ),
            (1, 0, 1, 1, 0, 1)
        );
        let e = w(BuiltinPreset::Espacios);
        assert_eq!(
            (
                count(&e, Zone::Sidebar),
                count(&e, Zone::Tabs),
                count(&e, Zone::Main)
            ),
            (1, 1, 2)
        );
        let o = w(BuiltinPreset::Orquestador);
        assert_eq!(
            (
                count(&o, Zone::Sidebar),
                count(&o, Zone::Tabs),
                count(&o, Zone::Main)
            ),
            (1, 1, 3)
        );
        // Vertical tabs sit inside the sidebar column, below its sections.
        let (sb, tabs) = (
            o.iter().find(|r| r.zone == Zone::Sidebar).unwrap(),
            o.iter().find(|r| r.zone == Zone::Tabs).unwrap(),
        );
        assert!((sb.x - tabs.x).abs() < EPS && (sb.w - tabs.w).abs() < EPS);
        assert!(tabs.y >= sb.y + sb.h - EPS);
        let c = w(BuiltinPreset::Chat);
        assert_eq!(
            (
                count(&c, Zone::Rail),
                count(&c, Zone::Right),
                count(&c, Zone::Main)
            ),
            (0, 1, 1)
        );
        let z = w(BuiltinPreset::Zen);
        assert_eq!(z.len(), 1);
        assert_eq!(
            z[0],
            WireRect {
                zone: Zone::Main,
                x: 0.0,
                y: 0.0,
                w: 100.0,
                h: 100.0
            }
        );
        // Left sidebar is right of the rail; right sidebar hugs the right edge.
        let e_sb = e.iter().find(|r| r.zone == Zone::Sidebar).unwrap();
        assert!((e_sb.x - 6.0).abs() < EPS);
    }

    #[test]
    fn wireframe_exhaustive_combinations_stay_valid() {
        let splits = [
            Splits::Single,
            Splits::TwoVertical,
            Splits::TwoHorizontal,
            Splits::OneAndTwoStacked,
            Splits::Grid2x2,
        ];
        let tabs = [
            TabsPosition::Top,
            TabsPosition::Sidebar,
            TabsPosition::Hidden,
        ];
        let sides = [SidebarSide::Left, SidebarSide::Right, SidebarSide::Hidden];
        let rails = [RailVisibility::Visible, RailVisibility::Hidden];
        let bars = [BottomBar::Compact, BottomBar::Full, BottomBar::Hidden];
        let panels = [None, Some(PanelId::new("git"))];
        let mut n = 0;
        for &s in &splits {
            for &t in &tabs {
                for &side in &sides {
                    for &r in &rails {
                        for &bar in &bars {
                            for p in &panels {
                                for (zen, width) in [(false, 180), (false, 480), (true, 300)] {
                                    let mut l = ResolvedLayout {
                                        splits: s,
                                        tabs_position: t,
                                        rail: r,
                                        bottom_bar: bar,
                                        right_panel: p.clone(),
                                        zen,
                                        ..Default::default()
                                    };
                                    l.sidebar.side = side;
                                    l.sidebar.width_px = width;
                                    l.normalize();
                                    check_tiling(&format!("{l:?}"), &wireframe(&l));
                                    n += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(n, 5 * 3 * 3 * 2 * 3 * 2 * 3);
    }

    #[test]
    fn wireframe_splits_counts() {
        for (s, n) in [
            (Splits::Single, 1),
            (Splits::TwoVertical, 2),
            (Splits::TwoHorizontal, 2),
            (Splits::OneAndTwoStacked, 3),
            (Splits::Grid2x2, 4),
        ] {
            let l = ResolvedLayout {
                splits: s,
                ..Default::default()
            };
            assert_eq!(count(&wireframe(&l), Zone::Main), n);
        }
    }

    #[test]
    fn unified_preset_is_shell_v2() {
        let u = ResolvedLayout::builtin(BuiltinPreset::EspaciosUnificados);
        assert_eq!(u.tabs_position, TabsPosition::Sidebar);
        assert_eq!(u.rail, RailVisibility::Hidden);
        assert_eq!(u.sidebar.side, SidebarSide::Left);
        assert_eq!(u.sidebar.sections, vec![SidebarSection::Spaces]);
        let s = &u.sidebar;
        assert!(s.show_actions && !s.panel_icons && s.nested_tabs && s.footer_usage);
        assert!(s.row_model && s.row_time);
        let ids: Vec<&str> = u
            .titlebar
            .panel_buttons
            .iter()
            .map(PanelId::as_str)
            .collect();
        assert_eq!(ids, DEFAULT_TITLEBAR_BUTTONS);
        let mut n = u.clone();
        assert!(n.normalize().is_empty());
        assert_eq!(
            BuiltinPreset::from_id("ESPACIOS_UNIFICADOS"),
            Some(BuiltinPreset::EspaciosUnificados)
        );
        // The classic presets keep the old chrome.
        for b in [
            BuiltinPreset::Terminal,
            BuiltinPreset::Espacios,
            BuiltinPreset::Orquestador,
            BuiltinPreset::Chat,
            BuiltinPreset::Zen,
        ] {
            let l = ResolvedLayout::builtin(b);
            assert!(!l.sidebar.nested_tabs && !l.sidebar.show_actions, "{b:?}");
            assert_eq!(l.titlebar.panel_buttons, vec![PanelId::new("layout")]);
        }
        // One full-height sidebar, no rail, no top tabs.
        let w = u.wireframe();
        assert_eq!(count(&w, Zone::Rail), 0);
        assert_eq!(count(&w, Zone::Tabs), 0);
        assert_eq!(count(&w, Zone::Sidebar), 1);
        let sb = w.iter().find(|r| r.zone == Zone::Sidebar).unwrap();
        assert!((sb.h - (100.0 - 6.0)).abs() < 0.01 && sb.x == 0.0);
    }

    #[test]
    fn sidebar_and_titlebar_options_roundtrip_as_overrides() {
        let mut c = LayoutConfig::default();
        c.select_preset(BuiltinPreset::EspaciosUnificados.into());
        let mut target = c.resolve();
        target.sidebar.footer_usage = false;
        target.sidebar.row_time = false;
        target.titlebar.panel_buttons = vec![PanelId::new("git"), PanelId::new("layout")];
        c.set_resolved(&target);
        assert_eq!(c.resolve(), target);
        let o = &c.overrides;
        assert_eq!(o.sidebar.as_ref().unwrap().footer_usage, Some(false));
        assert_eq!(o.sidebar.as_ref().unwrap().nested_tabs, None);
        assert_eq!(
            o.titlebar.as_ref().unwrap().panel_buttons,
            Some(vec![PanelId::new("git"), PanelId::new("layout")])
        );
        let text = toml::to_string(&Config {
            layout: c.clone(),
            ..Config::default()
        })
        .unwrap();
        assert!(text.contains("footer_usage = false"), "{text}");
        assert!(text.contains("panel_buttons"), "{text}");
        assert_eq!(Config::parse(&text).unwrap().config.layout, c);
        // Duplicates in the button list are dropped with a warning.
        let mut l = ResolvedLayout::default();
        l.titlebar.panel_buttons = vec![PanelId::new("git"), PanelId::new("git")];
        assert_eq!(l.normalize().len(), 1);
        assert_eq!(l.titlebar.panel_buttons.len(), 1);
    }

    #[test]
    fn new_config_fields_parse_validate_and_default() {
        let c = Config::default();
        assert_eq!(c.general.language, "es");
        assert!(c.general.confirm_close_running);
        assert!(!c.agents.oauth_usage_endpoint);
        assert_eq!(c.git.worktrees, WorktreeLocation::Beside);
        assert_eq!(c.plugins.effective_index_url(), DEFAULT_PLUGIN_INDEX_URL);
        assert!(DEFAULT_PLUGIN_INDEX_URL
            .starts_with("https://github.com/YewdielMartinez/Selachi/releases/"));
        assert!(!DEFAULT_PLUGIN_INDEX_URL.contains("OWNER"));
        let p = Config::parse(
            "[general]
language = \"es\"
confirm_close_running = false
[git]
external_editor = \"code -g\"
worktrees = \"inside\"
[plugins]
index_url = \"https://x.test/g.toml\"
[agents]
oauth_usage_endpoint = true
",
        )
        .unwrap();
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        assert!(!p.config.general.confirm_close_running);
        assert_eq!(p.config.git.external_editor, "code -g");
        assert_eq!(p.config.git.worktrees, WorktreeLocation::Inside);
        assert_eq!(
            p.config.plugins.effective_index_url(),
            "https://x.test/g.toml"
        );
        assert!(p.config.agents.oauth_usage_endpoint);
        let custom = Config::parse("[git]\nworktrees = 'D:\\wt'").unwrap().config;
        assert_eq!(
            custom.git.worktrees,
            WorktreeLocation::Custom(r"D:\wt".into())
        );
        assert!(Config::parse("[plugins]\nindex_url = \"http://insecure\"").is_err());
        let text = toml::to_string(&Config {
            git: GitConfig {
                worktrees: custom.git.worktrees.clone(),
                ..GitConfig::default()
            },
            ..Config::default()
        })
        .unwrap();
        assert_eq!(
            Config::parse(&text).unwrap().config.git.worktrees,
            custom.git.worktrees
        );
    }
