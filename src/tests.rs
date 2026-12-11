use super::*;
use openidea_plugin::{Location, Range, TextMatch, TextSearch, mock::MockHost};
const FACTORY: &str = include_str!("../fixtures/spike/factory/src/main/kotlin/Factory.kt");
const APP: &str = include_str!("../fixtures/spike/app/src/main/kotlin/Application.kt");
const LOCAL: &str = include_str!("../fixtures/spike/factory/src/main/kotlin/Wiring.kt");
const DECL: &str = "/project/factory/Factory.kt";

fn doc(src: &str) -> Document {
    Document {
        path: DECL.into(),
        language: "kotlin".into(),
        version: 1,
        text: src.into(),
    }
}

#[test]
fn gutter_click_collects_both_modules_and_both_argument_forms() {
    let mock = MockHost::install();
    mock.add_file(DECL, FACTORY);
    mock.add_file("app/Application.kt", APP);
    mock.add_file("factory/Wiring.kt", LOCAL);
    mock.on_search(|query, _| {
        assert_eq!(query.include, ["**/*.kt"]);
        let mut matches = vec![];
        for (path, src) in [
            (DECL, FACTORY),
            ("/project/app/Application.kt", APP),
            ("/project/factory/Wiring.kt", LOCAL),
        ] {
            for line in src.lines().filter(|line| line.contains(&query.pattern)) {
                matches.push(TextMatch {
                    location: Location {
                        path: path.into(),
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                    },
                    line: line.into(),
                });
            }
        }
        Ok(TextSearch {
            matches,
            limit_hit: false,
        })
    });
    let mut plugin = Wiring::default();
    let actions = plugin.gutter_actions(&doc(FACTORY));
    assert_eq!(actions.len(), 5);
    for (index, targets) in [
        (
            3,
            vec![
                ("/project/app/Application.kt", 3, 22),
                ("/project/factory/Wiring.kt", 2, 20),
            ],
        ),
        (
            4,
            vec![
                ("/project/app/Application.kt", 5, 26),
                ("/project/app/Application.kt", 6, 23),
            ],
        ),
    ] {
        let action = &actions[index];
        for (i, (path, line, col)) in targets.into_iter().enumerate() {
            mock.answer_next_prompt(Some(&[&i.to_string()]));
            plugin
                .run_command(
                    &action.command,
                    &mock.invocation(),
                    action.argument.as_deref(),
                )
                .unwrap();
            assert_eq!(
                mock.opened_locations().last(),
                Some(&(path.into(), line, col))
            );
            let pick = mock.pick_at_calls().pop().unwrap();
            assert_eq!(
                (pick.path.as_str(), pick.line, pick.keys.as_slice()),
                (DECL, action.line, [i.to_string()].as_slice())
            );
        }
    }
    mock.answer_next_prompt(None);
    plugin
        .run_command(
            "navigate",
            &mock.invocation(),
            actions[4].argument.as_deref(),
        )
        .unwrap();
    assert_eq!(mock.opened_locations().len(), 4);
    plugin
        .run_command(
            "navigate",
            &mock.invocation(),
            actions[0].argument.as_deref(),
        )
        .unwrap();
    assert_eq!(
        mock.opened_locations().last(),
        Some(&("/project/app/Application.kt".into(), 2, 18))
    );
}

#[test]
fn imports_nested_calls_arity_and_utf16_positions() {
    let mut plugin = Wiring::default();
    let decl = "package service\nfun make(first: Int = 0, second: String) = second";
    let tree = plugin.parser.parse(decl, None).unwrap();
    let fun = factories(tree.root_node(), decl).pop().unwrap();
    let src = "package consumer\nimport service.make as wire\nfun configure() {\n  use(wire(1, /*😀*/ \"ok\"))\n  service.make(second = \"qualified\")\n  make(1, \"unimported\")\n  obj.wire(1, \"method\")\n  wire(1)\n  wire(1, \"two\", 3)\n}";
    let tree = plugin.parser.parse(src, None).unwrap();
    let mut targets = vec![];
    collect(tree.root_node(), src, "Call.kt", &fun, 1, &mut targets);
    assert_eq!(
        targets
            .iter()
            .map(|t| (t.label.as_str(), t.pos))
            .collect::<Vec<_>>(),
        [
            ("\"ok\"", Position::new(3, 21)),
            ("\"qualified\"", Position::new(4, 24))
        ]
    );
}

#[test]
fn stale_declarations_and_incomplete_searches_do_not_navigate() {
    let mock = MockHost::install();
    let mut plugin = Wiring::default();
    let action = plugin.gutter_actions(&doc(FACTORY)).remove(0);
    mock.add_file(DECL, &format!("\n{FACTORY}"));
    assert!(matches!(
        plugin.run_command("navigate", &mock.invocation(), action.argument.as_deref()),
        Err(Error::Stale)
    ));
    mock.add_file(DECL, FACTORY);
    mock.on_search(|_, _| {
        Ok(TextSearch {
            matches: vec![],
            limit_hit: true,
        })
    });
    assert!(matches!(
        plugin.run_command("navigate", &mock.invocation(), action.argument.as_deref()),
        Err(Error::Failed(_))
    ));
    assert!(mock.opened_locations().is_empty());
}
