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
    assert!(
        actions
            .iter()
            .all(|a| a.tooltip == "Navigate to factory wiring argument")
    );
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
    let fun = factories(tree.root_node(), decl, "/project/Factory.kt")
        .pop()
        .unwrap();
    let src = "package consumer\nimport service.make as wire\nfun configure() {\n  use(wire(1, /*😀*/ \"ok\"))\n  service.make(second = \"qualified\")\n  make(1, \"unimported\")\n  obj.wire(1, \"method\")\n  wire(1)\n  wire(1, \"two\", 3)\n}";
    let tree = plugin.parser.parse(src, None).unwrap();
    let mut targets = vec![];
    collect(
        tree.root_node(),
        src,
        "Call.kt",
        &fun,
        1,
        &[],
        &mut targets,
        &mut |_| false,
    );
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

fn anchors(src: &str) -> Vec<String> {
    Wiring::default()
        .gutter_actions(&doc(src))
        .into_iter()
        .map(|a| {
            let (_, _, _, name, param): (String, u32, u32, String, String) =
                serde_json::from_str(a.argument.as_deref().unwrap()).unwrap();
            format!("{name}.{param}")
        })
        .collect()
}

fn wired(decl: &str, param: &str, call_sites: &[&str]) -> Vec<String> {
    let mut plugin = Wiring::default();
    let tree = plugin.parser.parse(decl, None).unwrap();
    let mut all = factories(tree.root_node(), decl, "/project/Factory.kt");
    let (index, slot) = all
        .iter()
        .enumerate()
        .find_map(|(i, f)| Some((i, f.params.iter().position(|p| p.name == param)?)))
        .unwrap();
    let fun = all.remove(index);
    let overloads = all
        .into_iter()
        .filter(|f| f.name == fun.name)
        .collect::<Vec<_>>();
    let trees = call_sites
        .iter()
        .map(|src| (*src, plugin.parser.parse(src, None).unwrap()))
        .collect::<Vec<_>>();
    let mut imported_takes = |lookup| {
        if let Lookup::Member(scope) = &lookup {
            return scope.hides(|ty, parents| {
                trees.iter().any(|(src, tree)| {
                    kotlin::ReceiverFacts::collect(tree.root_node(), src)
                        .hides(scope, ty, true, parents)
                })
            });
        }
        let Lookup::Callable {
            path: import,
            shape,
            scope,
            ..
        } = lookup
        else {
            return false;
        };
        trees.iter().any(|(src, tree)| {
            top_level_declarations(tree.root_node(), src)
                .iter()
                .any(|d| {
                    let full = if d.package.is_empty() {
                        d.name.to_owned()
                    } else {
                        format!("{}.{}", d.package, d.name)
                    };
                    full == import
                        && takes(
                            callables(tree.root_node(), src, d.position, &scope).as_deref(),
                            shape.as_ref(),
                        )
                })
        })
    };
    let mut targets = vec![];
    for src in call_sites {
        let tree = plugin.parser.parse(src, None).unwrap();
        collect(
            tree.root_node(),
            src,
            "Call.kt",
            &fun,
            slot,
            &overloads,
            &mut targets,
            &mut imported_takes,
        );
    }
    targets.into_iter().map(|t| t.label).collect()
}

#[test]
fn top_level_function_parameter_is_an_anchor() {
    assert_eq!(
        anchors("fun Factory(input: String) = Unit"),
        ["Factory.input"]
    );
}

#[test]
fn member_local_and_extension_function_parameters_are_not_anchors() {
    let src = "class FactoryOwner {\n    fun Factory(input: String) = Unit\n}\nfun owner() {\n    fun Factory(input: String) = Unit\n}\nfun String.Factory(input: String) = Unit";
    assert!(anchors(src).is_empty());
}

#[test]
fn named_argument_is_wired() {
    let src =
        "fun Factory(input: String) = Unit\n\nfun wire() {\n    Factory(input = \"target\")\n}";
    assert_eq!(wired(src, "input", &[src]), ["\"target\""]);
}

#[test]
fn trailing_lambda_after_parentheses_is_wired() {
    let src = "fun Factory(name: String, input: (String) -> String) = Unit\n\nfun wire() {\n    Factory(\"n\") { it }\n}";
    assert_eq!(wired(src, "input", &[src]), ["{ it }"]);
    assert_eq!(wired(src, "name", &[src]), ["\"n\""]);
}

#[test]
fn call_with_trailing_lambda_is_wired_once() {
    let src = "fun Factory(name: String, input: (String) -> String = { it }) = Unit\n\nfun wire() {\n    Factory(\"n\") { it }\n}";
    assert_eq!(wired(src, "name", &[src]), ["\"n\""]);
}

#[test]
fn local_declaration_named_like_the_factory_is_not_wired() {
    let decl = "fun Factory(x: Int) = x";
    assert!(
        wired(
            decl,
            "x",
            &["fun run(Factory: (Int) -> Unit) = Factory(42)"]
        )
        .is_empty()
    );
    assert!(
        wired(
            decl,
            "x",
            &["class W {\n    fun Factory(x: Int) = x\n    fun run() = Factory(42)\n}"]
        )
        .is_empty()
    );
    assert_eq!(wired(decl, "x", &["fun run() = Factory(42)"]), ["42"]);
}

#[test]
fn backticked_and_split_names_are_wired() {
    let decl = "fun Factory(x: Int) = x";
    assert_eq!(wired(decl, "x", &["fun run() = `Factory`(42)"]), ["42"]);
    assert_eq!(wired(decl, "x", &["fun run() = Factory(`x` = 42)"]), ["42"]);
    assert_eq!(
        wired(
            "fun `Factory`(`x`: Int) = x",
            "x",
            &["fun run() = Factory(x = 42)"]
        ),
        ["42"]
    );
    let decl = "package a\n\nfun Factory(x: Int) = x";
    assert_eq!(
        wired(decl, "x", &["fun run() = a\n    .Factory(42)"]),
        ["42"]
    );
}

#[test]
fn parameters_around_a_vararg_are_anchors_and_wired() {
    let decl = "fun Factory(dep: Int, vararg labels: String, tail: Int = 3) = dep";
    assert_eq!(anchors(decl), ["Factory.dep", "Factory.tail"]);
    let calls = [
        "fun a() = Factory(1, \"x\", \"y\")",
        "fun b() = Factory(2, *arr, tail = 4)",
        "fun c() = Factory(5)",
    ];
    assert_eq!(wired(decl, "dep", &calls), ["1", "2", "5"]);
    assert_eq!(wired(decl, "tail", &calls), ["3", "4", "3"]);
}

const HANDLE: &str = "fun handle(value: String): String = value\n";

#[test]
fn invocation_of_a_parameter_defaulting_to_a_reference_is_wired() {
    let step = "fun Step(input: String, handler: (String) -> String = ::handle) = handler(input)";
    assert_eq!(wired(HANDLE, "value", &[step]), ["input"]);
}

#[test]
fn explicit_invoke_of_a_parameter_defaulting_to_a_reference_is_wired() {
    let step =
        "fun Step(input: String, handler: (String) -> String = ::handle) = handler.invoke(input)";
    assert_eq!(wired(HANDLE, "value", &[step]), ["input"]);
}

#[test]
fn invocation_of_a_shadowing_local_is_not_wired() {
    let step = "fun Step(input: String, handler: (String) -> String = ::handle) = run {\n    val handler = { s: String -> s }\n    handler(input)\n}";
    assert!(wired(HANDLE, "value", &[step]).is_empty());
}

#[test]
fn invocation_of_a_parameter_defaulting_to_another_reference_is_not_wired() {
    let step = "fun Step(input: String, handler: (String) -> String = ::other) = handler(input)";
    assert!(wired(HANDLE, "value", &[step]).is_empty());
}

#[test]
fn invocation_of_a_parameter_defaulting_to_an_unimported_reference_is_not_wired() {
    let handle = "package impl\n\nfun handle(value: String): String = value\n";
    let step = "package app\n\nfun Step(input: String, handler: (String) -> String = ::handle) = handler(input)";
    assert!(wired(handle, "value", &[step]).is_empty());
    let imported = "package app\n\nimport impl.handle\n\nfun Step(input: String, handler: (String) -> String = ::handle) = handler(input)";
    assert_eq!(wired(handle, "value", &[imported]), ["input"]);
}

#[test]
fn positional_argument_is_wired() {
    let src = "fun Factory(input: String, output: String) = Unit\n\nfun wire() {\n    Factory(\"target\", output = \"other\")\n}";
    assert_eq!(wired(src, "input", &[src]), ["\"target\""]);
}

#[test]
fn overload_is_told_apart_by_named_arguments() {
    let src = "fun Factory(input: String) = Unit\nfun Factory(other: Int) = Unit\n\nfun wire() {\n    Factory(other = 1)\n    Factory(input = \"target\")\n}";
    assert_eq!(wired(src, "input", &[src]), ["\"target\""]);
}

#[test]
fn imported_function_is_wired() {
    let decl = "package factory\n\nfun Factory(input: String) = Unit";
    let call = "package wiring\n\nimport factory.Factory\n\nfun wire() {\n    Factory(input = \"target\")\n}";
    assert_eq!(wired(decl, "input", &[decl, call]), ["\"target\""]);
}

#[test]
fn fully_qualified_call_is_wired() {
    let decl = "package factory\n\nfun Factory(input: String) = Unit";
    let call = "package wiring\n\nfun wire() {\n    factory.Factory(input = \"target\")\n}";
    assert_eq!(wired(decl, "input", &[decl, call]), ["\"target\""]);
}

#[test]
fn same_name_from_another_package_is_not_wired() {
    let decl = "package factory\n\nfun Factory(input: String) = Unit";
    let call = "package wiring\n\nimport other.Factory\n\nfun wire() {\n    Factory(input = \"elsewhere\")\n}";
    assert!(wired(decl, "input", &[call]).is_empty());
}

#[test]
fn type_imported_under_the_factory_name_does_not_hide_calls() {
    let src = "package steps\n\nimport domain.StoreStep\n\nfun StoreStep(db: Database) = StoreStep(\n    store = Insert(db)\n)\n\nfun StoreStep(store: suspend (Envelope) -> Long?): StoreStep = { store(it) }\n";
    assert_eq!(wired(src, "store", &[src]), ["Insert(db)"]);
}

const STEPS: &str = "package steps\n\nfun Step(db: Database) = Step(\n    store = Insert(db)\n)\n\nfun Step(store: suspend (Envelope) -> Long?): Step = { store(it) }\n";
const STEPS_PATH: &str = "/project/steps/Steps.kt";
const APP_PATH: &str = "/project/app/App.kt";
const APP_CALL: &str = "package app\n\nimport steps.Step\n\nval step = Step(database)\n";
const DATABASE_TYPE: &str = r#"[{"range":{"start":{"line":4,"character":16},"end":{"line":4,"character":24}},"hint":"<b>Database</b>"},{"range":{"start":{"line":4,"character":11},"end":{"line":4,"character":25}},"hint":"<b>Step</b>"}]"#;

fn overload_project(mock: &MockHost) {
    mock.add_file(STEPS_PATH, STEPS);
    mock.add_file(APP_PATH, APP_CALL);
    mock.on_search(|query, _| {
        let matches = [(STEPS_PATH, STEPS), (APP_PATH, APP_CALL)]
            .into_iter()
            .filter(|(_, src)| src.contains(&query.pattern))
            .map(|(path, _)| TextMatch {
                location: Location {
                    path: path.into(),
                    range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                },
                line: String::new(),
            })
            .collect();
        Ok(TextSearch {
            matches,
            limit_hit: false,
        })
    });
}

fn navigate_from(mock: &MockHost, param: &str) {
    let mut plugin = Wiring::default();
    let doc = Document {
        path: STEPS_PATH.into(),
        language: "kotlin".into(),
        version: 1,
        text: STEPS.into(),
    };
    let action = plugin
        .gutter_actions(&doc)
        .into_iter()
        .find(|a| {
            a.argument
                .as_deref()
                .unwrap()
                .ends_with(&format!("\"{param}\"]"))
        })
        .unwrap();
    plugin
        .run_command(
            &action.command,
            &mock.invocation(),
            action.argument.as_deref(),
        )
        .unwrap();
}

#[test]
fn argument_type_from_the_language_server_picks_the_overload() {
    let mock = MockHost::install().with_capabilities(&["project.read", "lsp:kotlin-lsp"]);
    overload_project(&mock);
    mock.set_language_server_response("kotlin-lsp", "intellij/expressionType", DATABASE_TYPE);
    navigate_from(&mock, "db");
    assert_eq!(mock.opened_locations(), [(APP_PATH.into(), 4, 16)]);
    navigate_from(&mock, "store");
    assert_eq!(mock.opened_locations()[1], (STEPS_PATH.into(), 3, 12));
    let request = &mock.language_server_requests()[0];
    assert_eq!(request.method, "intellij/expressionType");
    assert!(
        request
            .params
            .as_deref()
            .unwrap()
            .contains("file:///project/app/App.kt")
    );
}

#[test]
fn overloads_stay_listed_without_the_language_server() {
    let mock = MockHost::install().with_capabilities(&["project.read"]);
    overload_project(&mock);
    mock.set_language_server_response("kotlin-lsp", "intellij/expressionType", DATABASE_TYPE);
    mock.answer_next_prompt(Some(&["0"]));
    navigate_from(&mock, "store");
    assert_eq!(mock.opened_locations(), [(APP_PATH.into(), 4, 16)]);
}

#[test]
fn types_compare_without_qualifiers_markup_or_parameter_names() {
    assert!(same_type(
        &plain_hint("<b>suspend (reactionId: co.lety.ReactionId) -&gt; Unit</b>"),
        "suspend (ReactionId) -> Unit"
    ));
    assert!(same_type(
        &plain_hint("List&lt;kotlin.String&gt;"),
        "List<String>"
    ));
    assert!(!same_type("Database", "Database?"));
}

#[test]
fn chooser_rows_show_a_concise_argument_its_container_and_file_line() {
    let mut plugin = Wiring::default();
    let decl = "fun make(value: Any) = value";
    let tree = plugin.parser.parse(decl, None).unwrap();
    let fun = factories(tree.root_node(), decl, "/project/Factory.kt")
        .pop()
        .unwrap();
    let src = "class Producer {\n  fun produce() = make(value = { event,\n    context -> handle(event) })\n  companion object { val a = make({ handle() }) }\n}\nfun wire() = make(\"a very long argument that keeps going well past the popup limit\")\nval top = make(1)";
    let tree = plugin.parser.parse(src, None).unwrap();
    let mut targets = vec![];
    collect(
        tree.root_node(),
        src,
        "/project/app/Wiring.kt",
        &fun,
        0,
        &[],
        &mut targets,
        &mut |_| false,
    );
    let rows = targets
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let item = t.pick_item(i, false);
            (item.label, item.description.unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            (
                "{ event, context -> … }".into(),
                "Producer.produce() · Wiring.kt:2".into()
            ),
            ("{ handle() }".into(), "Companion · Wiring.kt:4".into()),
            (
                "\"a very long argument that keeps going well pas…".into(),
                "wire() · Wiring.kt:6".into()
            ),
            ("1".into(), "Wiring · Wiring.kt:7".into()),
        ] as [(String, String); 4]
    );
}

fn navigate_rows(mock: &MockHost, files: &[(&str, &str)]) -> Vec<String> {
    let decl = "package wire\nfun make(value: Int) = value";
    let decl_path = "/project/core/src/main/kotlin/Make.kt";
    mock.add_file(decl_path, decl);
    let mut paths = vec![];
    for (path, src) in files {
        mock.add_file(path, src);
        paths.push(path.to_string());
    }
    mock.on_search(move |_, _| {
        Ok(TextSearch {
            matches: paths
                .iter()
                .map(|p| TextMatch {
                    location: Location {
                        path: p.clone(),
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                    },
                    line: String::new(),
                })
                .collect(),
            limit_hit: false,
        })
    });
    let mut plugin = Wiring::default();
    let action = plugin
        .gutter_actions(&Document {
            path: decl_path.into(),
            language: "kotlin".into(),
            version: 1,
            text: decl.into(),
        })
        .remove(0);
    let mut opened = vec![];
    for i in 0.. {
        mock.answer_next_prompt(Some(&[&i.to_string()]));
        let before = mock.opened_locations().len();
        if plugin
            .run_command("navigate", &mock.invocation(), action.argument.as_deref())
            .is_err()
            || mock.opened_locations().len() == before
        {
            break;
        }
        opened.push(mock.opened_locations().last().unwrap().0.clone());
        if opened.len() > 1 && opened[0] == *opened.last().unwrap() {
            opened.pop();
            break;
        }
    }
    opened
}

const MAIN_CALL: (&str, &str) = (
    "/project/app/src/main/kotlin/App.kt",
    "import wire.make\nval a = make(1)",
);
const TEST_CALLS: [(&str, &str); 3] = [
    (
        "/project/app/src/test/kotlin/AppTest.kt",
        "import wire.make\nval b = make(2)",
    ),
    (
        "/project/app/src/integrationTest/kotlin/AppIT.kt",
        "import wire.make\nval c = make(3)",
    ),
    (
        "/project/app/src/testFixtures/kotlin/Fixture.kt",
        "import wire.make\nval d = make(4)",
    ),
];

#[test]
fn test_sources_are_hidden_by_default() {
    let mock = MockHost::install();
    let mut files = vec![MAIN_CALL];
    files.extend(TEST_CALLS);
    assert_eq!(navigate_rows(&mock, &files), [MAIN_CALL.0]);
}

#[test]
fn test_sources_follow_production_ones_when_the_setting_is_off() {
    let mock = MockHost::install();
    mock.set_setting("showOnlyProductionTargets", "false");
    let mut files = TEST_CALLS.to_vec();
    files.push(MAIN_CALL);
    assert_eq!(
        navigate_rows(&mock, &files),
        [
            MAIN_CALL.0,
            "/project/app/src/integrationTest/kotlin/AppIT.kt",
            "/project/app/src/test/kotlin/AppTest.kt",
            "/project/app/src/testFixtures/kotlin/Fixture.kt",
        ]
    );
}

#[test]
fn only_test_call_sites_explain_the_setting() {
    let mock = MockHost::install();
    assert!(navigate_rows(&mock, &TEST_CALLS[..1]).is_empty());
    assert!(
        mock.notifications()
            .last()
            .is_some_and(|n| n.body.contains("Show only production targets"))
    );
}

#[test]
fn test_paths_are_classified_by_source_set() {
    for (path, test) in [
        ("/project/app/src/test/kotlin/A.kt", true),
        ("/project/app/src/jvmTest/kotlin/A.kt", true),
        ("/project/app/src/testFixtures/kotlin/A.kt", true),
        ("/project/app/src/main/kotlin/test/A.kt", false),
        ("/project/test/src/main/kotlin/A.kt", false),
        ("/project/src/main/kotlin/A.kt", false),
    ] {
        assert_eq!(in_tests(path, "/project"), test, "{path}");
    }
}

#[test]
fn omitted_argument_is_wired_to_the_default_value() {
    assert_eq!(
        wired(
            "fun Factory(input: (String) -> String = ::gatherInput) = Unit",
            "input",
            &["fun wire() {\n    Factory()\n}"],
        ),
        ["::gatherInput"]
    );
}

#[test]
fn default_value_is_ignored_when_every_call_passes_the_argument() {
    assert_eq!(
        wired(
            "fun Factory(input: String = \"default\") = Unit",
            "input",
            &["fun wire() {\n    Factory(input = \"explicit\")\n}"],
        ),
        ["\"explicit\""]
    );
}

#[test]
fn default_value_is_listed_once_alongside_explicit_wirings() {
    let mock = MockHost::install();
    let decl_path = "/project/core/src/main/kotlin/Factory.kt";
    let decl = "fun Factory(input: String = \"default\") = Unit";
    let calls = [
        (
            "/project/app/src/main/kotlin/App.kt",
            "fun wire() {\n    Factory(input = \"explicit\")\n    Factory()\n}",
        ),
        (
            "/project/app/src/main/kotlin/More.kt",
            "val more = Factory()",
        ),
        (
            "/project/app/src/test/kotlin/AppTest.kt",
            "val test = Factory()",
        ),
    ];
    mock.add_file(decl_path, decl);
    for (path, src) in calls {
        mock.add_file(path, src);
    }
    mock.on_search(move |_, _| {
        Ok(TextSearch {
            matches: calls
                .iter()
                .map(|(p, _)| TextMatch {
                    location: Location {
                        path: p.to_string(),
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                    },
                    line: String::new(),
                })
                .collect(),
            limit_hit: false,
        })
    });
    let mut plugin = Wiring::default();
    let action = plugin
        .gutter_actions(&Document {
            path: decl_path.into(),
            language: "kotlin".into(),
            version: 1,
            text: decl.into(),
        })
        .remove(0);
    for (answer, opened) in [
        ("0", ("/project/app/src/main/kotlin/App.kt", 1, 20)),
        ("1", (decl_path, 0, 28)),
    ] {
        mock.answer_next_prompt(Some(&[answer]));
        plugin
            .run_command("navigate", &mock.invocation(), action.argument.as_deref())
            .unwrap();
        assert_eq!(
            mock.opened_locations().last(),
            Some(&(opened.0.into(), opened.1, opened.2))
        );
    }
    mock.answer_next_prompt(Some(&["2"]));
    assert!(
        plugin
            .run_command("navigate", &mock.invocation(), action.argument.as_deref())
            .is_err()
    );
}

fn dive(files: &[(&str, &str)]) -> Option<(String, u32, u32)> {
    dive_from(files, 0)
}

fn dive_from(files: &[(&str, &str)], anchor: usize) -> Option<(String, u32, u32)> {
    dive_with(files, anchor, false)
}

fn recursive_dive(files: &[(&str, &str)]) -> Option<(String, u32, u32)> {
    dive_with(files, 0, true)
}

fn dive_with(files: &[(&str, &str)], anchor: usize, recursive: bool) -> Option<(String, u32, u32)> {
    dive_counting(files, anchor, recursive).0
}

fn dive_counting(
    files: &[(&str, &str)],
    anchor: usize,
    recursive: bool,
) -> (Option<(String, u32, u32)>, usize, usize) {
    let searches = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = searches.clone();
    let mock = MockHost::install();
    if recursive {
        mock.set_setting("recursiveDeepDive", "true");
    }
    let files = files
        .iter()
        .map(|(path, src)| {
            let path = if path.starts_with('/') {
                path.to_string()
            } else {
                format!("/project/src/main/kotlin/{path}")
            };
            (path, src.to_string())
        })
        .collect::<Vec<_>>();
    for (path, src) in &files {
        mock.add_file(path, src);
    }
    let (decl_path, decl) = files[0].clone();
    mock.on_search(move |query, _| {
        counter.set(counter.get() + 1);
        Ok(TextSearch {
            matches: files
                .iter()
                .filter(|(_, src)| src.contains(&query.pattern))
                .map(|(path, _)| TextMatch {
                    location: Location {
                        path: path.clone(),
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                    },
                    line: String::new(),
                })
                .collect(),
            limit_hit: false,
        })
    });
    let mut plugin = Wiring::default();
    let action = plugin
        .gutter_actions(&Document {
            path: decl_path,
            language: "kotlin".into(),
            version: 1,
            text: decl,
        })
        .remove(anchor);
    mock.answer_next_prompt(Some(&["0"]));
    plugin
        .run_command("navigate", &mock.invocation(), action.argument.as_deref())
        .unwrap();
    (mock.opened_locations().pop(), searches.get(), plugin.parses)
}

fn at(file: &str, line: u32, character: u32) -> Option<(String, u32, u32)> {
    Some((format!("/project/src/main/kotlin/{file}"), line, character))
}

const DIVE_FACTORY: &str = "fun Factory(input: (String) -> String) = Unit\n";

#[test]
fn single_call_argument_opens_the_called_function() {
    let app = "fun GatherInput(dependency: String): (String) -> String = { it }\n\nfun wire() {\n    Factory(input = GatherInput(\"dependency\"))\n}";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 0, 4)
    );
}

#[test]
fn val_initializer_is_followed_to_the_called_function() {
    let app = "fun saveEventImpl(database: String): (String) -> String = { it }\n\nfun wire() {\n    val saveEvent = saveEventImpl(\"database\")\n    Factory(input = saveEvent)\n}";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 0, 4)
    );
}

#[test]
fn callable_reference_opens_the_referenced_function() {
    let app = "fun gatherInput(value: String): String = value\n\nfun wire() {\n    Factory(input = ::gatherInput)\n}";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 0, 4)
    );
}

#[test]
fn single_call_lambda_opens_the_called_function() {
    let app = "fun gatherInput(value: String, prefix: String): String = prefix + value\n\nfun wire() {\n    Factory(input = { gatherInput(it, \"prefix\") })\n}";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 0, 4)
    );
}

#[test]
fn lambda_doing_more_than_one_call_stays_on_the_argument() {
    let app = "fun gatherInput(value: String): String = value\n\nfun wire() {\n    Factory(input = { value -> gatherInput(value).trim() })\n}";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 3, 20)
    );
}

#[test]
fn library_call_stays_on_the_argument() {
    let factory = "fun Factory(input: List<String>) = Unit\n";
    let app = "fun wire() {\n    Factory(input = listOf(\"value\"))\n}";
    assert_eq!(
        dive(&[("Factory.kt", factory), ("App.kt", app)]),
        at("App.kt", 1, 20)
    );
}

#[test]
fn calls_reaching_the_same_function_collapse_to_it() {
    let impl_ = "fun GatherInput(dependency: String): (String) -> String = { it }\n";
    let first = "fun firstApp() {\n    Factory(input = GatherInput(\"first\"))\n}";
    let second = "fun secondApp() {\n    val gatherInput = GatherInput(\"second\")\n    Factory(input = gatherInput)\n}";
    assert_eq!(
        dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("Impl.kt", impl_),
            ("First.kt", first),
            ("Second.kt", second),
        ]),
        at("Impl.kt", 0, 4)
    );
}

#[test]
fn calls_reaching_different_functions_are_listed() {
    let app = "fun one(): (String) -> String = { it }\nfun two(): (String) -> String = { it }\n\nfun wire() {\n    Factory(input = one())\n    Factory(input = two())\n}";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 4, 20)
    );
}

#[test]
fn imported_function_wins_over_a_same_named_one_elsewhere() {
    let factory = "package wire\nfun Factory(input: (String) -> String) = Unit\n";
    let picked = "package impl\nfun gather(): (String) -> String = { it }\n";
    let other = "package other\nfun gather(): (String) -> String = { it }\n";
    let app =
        "import wire.Factory\nimport impl.gather\n\nfun wire() {\n    Factory(input = gather())\n}";
    assert_eq!(
        dive(&[
            ("Factory.kt", factory),
            ("Picked.kt", picked),
            ("Other.kt", other),
            ("App.kt", app),
        ]),
        at("Picked.kt", 1, 4)
    );
}

#[test]
fn member_function_shadows_a_top_level_one() {
    let app = "fun gather(): (String) -> String = { it }\n\nclass Wiring {\n    fun gather(): (String) -> String = { it }\n    fun wire() = Factory(input = gather())\n}";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 4, 33)
    );
}

#[test]
fn parameter_shadows_a_val_of_the_same_name() {
    let app = "fun gather(): (String) -> String = { it }\nval input = gather()\n\nfun wire(input: (String) -> String) {\n    Factory(input = input)\n}";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 4, 20)
    );
}

#[test]
fn default_reference_opens_the_referenced_function() {
    let factory = "fun Factory(input: (String) -> String = ::gatherInput) = Unit\n\nfun gatherInput(value: String): String = value\n";
    let app = "fun wire() {\n    Factory()\n}";
    assert_eq!(
        dive(&[("Factory.kt", factory), ("App.kt", app)]),
        at("Factory.kt", 2, 4)
    );
}

const GATHER: &str = "fun gather(): (String) -> String = { it }\n";

fn opens_gather(app: &str) -> bool {
    dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]) == at("App.kt", 0, 4)
}

#[test]
fn for_loop_variable_shadows_a_val_of_the_same_name() {
    assert!(!opens_gather(&format!(
        "{GATHER}val input = gather()\nfun wire(xs: List<(String) -> String>) {{\n    for (input in xs) Factory(input = input)\n}}"
    )));
}

#[test]
fn catch_parameter_shadows_a_val_of_the_same_name() {
    assert!(!opens_gather(&format!(
        "{GATHER}val input = gather()\nfun wire() {{\n    try {{}} catch (input: Exception) {{ Factory(input = input) }}\n}}"
    )));
}

#[test]
fn destructured_lambda_parameter_shadows_a_val_of_the_same_name() {
    assert!(!opens_gather(&format!(
        "{GATHER}val input = gather()\nfun wire(m: Map<(String) -> String, Int>) {{\n    m.forEach {{ (input, _) -> Factory(input = input) }}\n}}"
    )));
}

#[test]
fn when_subject_shadows_a_val_of_the_same_name() {
    assert!(!opens_gather(&format!(
        "{GATHER}val input = gather()\nfun wire(x: (String) -> String) {{\n    when (val input = x) {{ else -> Factory(input = input) }}\n}}"
    )));
}

#[test]
fn destructuring_declaration_shadows_a_val_of_the_same_name() {
    assert!(!opens_gather(&format!(
        "{GATHER}val input = gather()\nfun wire(p: Pair<(String) -> String, Int>) {{\n    val (input, _) = p\n    Factory(input = input)\n}}"
    )));
}

#[test]
fn parameter_shadows_a_called_function() {
    assert!(!opens_gather(&format!(
        "{GATHER}fun wire(gather: () -> ((String) -> String)) {{\n    Factory(input = gather())\n}}"
    )));
}

#[test]
fn local_val_shadows_a_called_function() {
    assert!(!opens_gather(&format!(
        "{GATHER}fun wire() {{\n    val gather = {{ {{ s: String -> s }} }}\n    Factory(input = gather())\n}}"
    )));
}

#[test]
fn constructor_property_shadows_a_called_function() {
    assert!(!opens_gather(&format!(
        "{GATHER}class W(val gather: () -> ((String) -> String)) {{\n    fun wire() = Factory(input = gather())\n}}"
    )));
}

#[test]
fn companion_member_shadows_a_called_function() {
    assert!(!opens_gather(&format!(
        "{GATHER}class W {{\n    companion object {{\n        fun gather(): (String) -> String = {{ it }}\n    }}\n    fun wire() = Factory(input = gather())\n}}"
    )));
}

#[test]
fn enum_member_shadows_a_called_function() {
    assert!(!opens_gather(&format!(
        "{GATHER}enum class E {{\n    A;\n    fun gather(): (String) -> String = {{ it }}\n    fun wire() = Factory(input = gather())\n}}"
    )));
}

#[test]
fn earlier_parameter_shadows_a_function_called_in_a_default() {
    let factory = "fun Factory(gather: () -> ((String) -> String), input: (String) -> String = gather()) = Unit\n";
    let app = "fun wire() {\n    Factory({ { it } })\n}";
    assert_eq!(
        dive_from(
            &[
                ("Factory.kt", factory),
                ("Impl.kt", GATHER),
                ("App.kt", app)
            ],
            1
        ),
        at("Factory.kt", 0, 76)
    );
}

#[test]
fn calling_a_call_result_stays_on_the_argument() {
    let app = "fun gather(): () -> ((String) -> String) = { { it } }\nfun wire() {\n    Factory(input = gather()())\n}";
    assert!(!opens_gather(app));
}

#[test]
fn call_with_a_trailing_lambda_opens_the_called_function() {
    let app = "fun gather(f: () -> Unit): (String) -> String = { it }\nfun wire() {\n    Factory(input = gather() { })\n}";
    assert!(opens_gather(app));
}

#[test]
fn call_inside_an_extension_function_stays_on_the_argument() {
    assert!(!opens_gather(&format!(
        "{GATHER}class Config {{\n    fun gather(): (String) -> String = {{ it }}\n}}\nfun Config.wire() = Factory(input = gather())\n"
    )));
}

#[test]
fn call_inside_a_lambda_opens_the_called_function() {
    assert!(opens_gather(&format!(
        "{GATHER}fun wire() = module {{\n    single {{ Factory(input = gather()) }}\n}}\n"
    )));
}

const WIRE_FACTORY: &str = "package wire\nfun Factory(input: (String) -> String) = Unit\n";
const IMPL_GATHER: &str = "package impl\nfun gather(): (String) -> String = { it }\n";

#[test]
fn same_package_class_wins_over_a_star_imported_function() {
    let impl_ = "package impl\nfun Gather(): (String) -> String = { it }\n";
    let app = "package app\nimport wire.Factory\nimport impl.*\nclass Gather : (String) -> String {\n    override fun invoke(s: String) = s\n}\nfun wire() = Factory(input = Gather())\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", WIRE_FACTORY),
            ("Impl.kt", impl_),
            ("App.kt", app)
        ]),
        at("App.kt", 6, 29)
    );
}

#[test]
fn same_package_function_wins_over_a_star_imported_one() {
    let own = "package app\nfun gather(): (String) -> String = { it }\n";
    let app =
        "package app\nimport wire.Factory\nimport impl.*\nfun wire() = Factory(input = gather())\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", WIRE_FACTORY),
            ("Impl.kt", IMPL_GATHER),
            ("Own.kt", own),
            ("App.kt", app)
        ]),
        at("Own.kt", 1, 4)
    );
}

#[test]
fn property_of_the_same_name_stays_on_the_argument() {
    let own = "package app\nval gather: () -> ((String) -> String) = { { it } }\n";
    let app =
        "package app\nimport wire.Factory\nimport impl.*\nfun wire() = Factory(input = gather())\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", WIRE_FACTORY),
            ("Impl.kt", IMPL_GATHER),
            ("Own.kt", own),
            ("App.kt", app)
        ]),
        at("App.kt", 3, 29)
    );
}

#[test]
fn star_imported_function_is_opened() {
    let app =
        "package app\nimport wire.Factory\nimport impl.*\nfun wire() = Factory(input = gather())\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", WIRE_FACTORY),
            ("Impl.kt", IMPL_GATHER),
            ("App.kt", app)
        ]),
        at("Impl.kt", 1, 4)
    );
}

#[test]
fn function_imported_under_an_alias_is_opened() {
    let app = "package app\nimport wire.Factory\nimport impl.gather as g\nfun wire() = Factory(input = g())\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", WIRE_FACTORY),
            ("Impl.kt", IMPL_GATHER),
            ("App.kt", app)
        ]),
        at("Impl.kt", 1, 4)
    );
}

#[test]
fn overloaded_function_stays_on_the_argument() {
    assert!(!opens_gather(&format!(
        "{GATHER}fun gather(x: Int): (String) -> String = {{ it }}\nfun wire() = Factory(input = gather())\n"
    )));
}

#[test]
fn default_and_explicit_argument_reaching_different_functions_are_listed() {
    let factory = "fun one(): (String) -> String = { it }\nfun Factory(input: (String) -> String = one()) = Unit\n";
    let app = "fun two(): (String) -> String = { it }\nfun wire() {\n    Factory()\n    Factory(input = two())\n}";
    assert_eq!(
        dive(&[("Factory.kt", factory), ("App.kt", app)]),
        at("App.kt", 3, 20)
    );
}

#[test]
fn lambda_for_a_parameter_with_a_receiver_stays_on_the_argument() {
    let factory = "fun Factory(input: Config.() -> String) = Unit\n";
    let app = "fun gather(): String = \"\"\nfun wire() = Factory { gather() }\n";
    assert_eq!(
        dive(&[("Factory.kt", factory), ("App.kt", app)]),
        at("App.kt", 1, 21)
    );
}

#[test]
fn default_lambda_for_a_parameter_with_a_receiver_stays_on_the_default() {
    let factory = "fun gather(): String = \"\"\nfun Factory(input: (Config.() -> String)? = { gather() }) = Unit\n";
    let app = "fun wire() = Factory()\n";
    assert_eq!(
        dive(&[("Factory.kt", factory), ("App.kt", app)]),
        at("Factory.kt", 1, 44)
    );
}

#[test]
fn call_inside_a_class_with_a_supertype_stays_on_the_argument() {
    assert!(!opens_gather(&format!(
        "{GATHER}open class Base\nclass W : Base() {{\n    fun wire() = Factory(input = gather())\n}}\n"
    )));
}

#[test]
fn call_inside_a_class_without_a_supertype_opens_the_called_function() {
    assert!(opens_gather(&format!(
        "{GATHER}class W {{\n    fun wire() = Factory(input = gather())\n}}\n"
    )));
}

#[test]
fn private_function_in_another_file_is_not_opened() {
    let hidden = "package app\nprivate fun gather(): (String) -> String = { it }\n";
    let app =
        "package app\nimport wire.Factory\nimport impl.*\nfun wire() = Factory(input = gather())\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", WIRE_FACTORY),
            ("Impl.kt", IMPL_GATHER),
            ("Hidden.kt", hidden),
            ("App.kt", app)
        ]),
        at("Impl.kt", 1, 4)
    );
}

#[test]
fn private_function_in_the_same_file_is_opened() {
    let app = "package app\nimport wire.Factory\nimport impl.*\nprivate fun gather(): (String) -> String = { it }\nfun wire() = Factory(input = gather())\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", WIRE_FACTORY),
            ("Impl.kt", IMPL_GATHER),
            ("App.kt", app)
        ]),
        at("App.kt", 3, 12)
    );
}

#[test]
fn val_with_a_custom_getter_is_not_followed() {
    assert!(!opens_gather(&format!(
        "{GATHER}class W {{\n    val input = gather()\n        get() = {{ s: String -> field(s) + s }}\n    fun wire() = Factory(input = input)\n}}\n"
    )));
}

#[test]
fn gutter_action_opens_the_invocation_argument_of_a_function_value() {
    let step = "fun Step(input: String, handler: (String) -> String = ::handle) = handler(input)\n";
    assert_eq!(
        dive(&[("Handle.kt", HANDLE), ("Step.kt", step)]),
        at("Step.kt", 0, 74)
    );
}

const CHAIN_APP: &str = "fun GatherInput(dependency: String) = GatherInputImpl(dependency)\n\nfun wire() {\n    Factory(input = GatherInput(\"dependency\"))\n}";
const CHAIN_IMPL: &str =
    "fun GatherInputImpl(dependency: String): (String) -> String = { value -> dependency + value }";

#[test]
fn recursive_deep_dive_follows_an_expression_bodied_chain() {
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("App.kt", CHAIN_APP),
            ("Impl.kt", CHAIN_IMPL)
        ]),
        at("Impl.kt", 0, 4)
    );
}

#[test]
fn deep_dive_stops_at_the_called_function_without_the_setting() {
    assert_eq!(
        dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("App.kt", CHAIN_APP),
            ("Impl.kt", CHAIN_IMPL)
        ]),
        at("App.kt", 0, 4)
    );
}

#[test]
fn recursive_deep_dive_follows_a_single_return_statement() {
    let app = "fun GatherInput(dependency: String): (String) -> String {\n    // delegates\n    return GatherInputImpl(dependency)\n}\n\nfun wire() {\n    Factory(input = GatherInput(\"dependency\"))\n}";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("App.kt", app),
            ("Impl.kt", CHAIN_IMPL)
        ]),
        at("Impl.kt", 0, 4)
    );
}

#[test]
fn recursive_deep_dive_stops_at_a_body_doing_more_than_one_thing() {
    let app = "fun GatherInput(dependency: String): (String) -> String {\n    log(dependency)\n    return GatherInputImpl(dependency)\n}\n\nfun wire() {\n    Factory(input = GatherInput(\"dependency\"))\n}";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("App.kt", app),
            ("Impl.kt", CHAIN_IMPL)
        ]),
        at("App.kt", 0, 4)
    );
}

#[test]
fn recursive_deep_dive_stops_a_chain_at_the_depth_limit() {
    let app = "fun Step0() = Step1()\nfun Step1() = Step2()\nfun Step2() = Step3()\nfun Step3() = Step4()\nfun Step4() = Step5()\nfun Step5() = Step6()\nfun Step6() = Step7()\nfun Step7() = \"done\"\nfun wire() {\n    Factory(input = Step0())\n}";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", "fun Factory(input: String) = Unit\n"),
            ("App.kt", app)
        ]),
        at("App.kt", 5, 4)
    );
}

#[test]
fn recursive_deep_dive_stops_a_cycle_where_it_started() {
    let app =
        "fun Ping() = Pong()\nfun Pong() = Ping()\nfun wire() {\n    Factory(input = Ping())\n}";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", "fun Factory(input: String) = Unit\n"),
            ("App.kt", app)
        ]),
        at("App.kt", 0, 4)
    );
}

const MODULE: &str = "fun Module(gather: (String) -> String) = Factory(input = gather)\n";
const GATHER_INPUT: &str =
    "fun GatherInput(dependency: String): (String) -> String = { value -> dependency + value }\n";

#[test]
fn recursive_deep_dive_follows_a_parameter_passed_through_to_the_outer_wiring() {
    let app = "fun wire() {\n    Module(gather = GatherInput(\"dependency\"))\n}";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("Module.kt", MODULE),
            ("Gather.kt", GATHER_INPUT),
            ("App.kt", app)
        ]),
        at("Gather.kt", 0, 4)
    );
}

#[test]
fn passed_through_parameter_stays_on_the_argument_without_the_setting() {
    let app = "fun wire() {\n    Module(gather = GatherInput(\"dependency\"))\n}";
    assert_eq!(
        dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("Module.kt", MODULE),
            ("Gather.kt", GATHER_INPUT),
            ("App.kt", app)
        ]),
        at("Module.kt", 0, 57)
    );
}

#[test]
fn recursive_deep_dive_follows_a_val_holding_a_passed_through_parameter() {
    let module = "fun Module(gather: (String) -> String) {\n    val step = gather\n    Factory(input = step)\n}\n";
    let app = "fun wire() {\n    Module(gather = GatherInput(\"dependency\"))\n}";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("Module.kt", module),
            ("Gather.kt", GATHER_INPUT),
            ("App.kt", app)
        ]),
        at("Gather.kt", 0, 4)
    );
}

#[test]
fn recursive_deep_dive_combines_pass_through_and_a_chain() {
    let app = "fun wire() {\n    Module(gather = GatherInput(\"dependency\"))\n}";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("Module.kt", MODULE),
            (
                "App.kt",
                CHAIN_APP.replace("Factory(input", "Module(gather").as_str()
            ),
            ("Impl.kt", CHAIN_IMPL),
            ("Wire.kt", app)
        ]),
        at("Impl.kt", 0, 4)
    );
}

#[test]
fn recursive_deep_dive_shares_the_depth_limit_between_pass_through_and_a_chain() {
    let app = "fun Factory(input: String) = Unit\nfun Module1(value: String) = Factory(input = value)\nfun Module2(value: String) = Module1(value = value)\nfun Module3(value: String) = Module2(value = value)\nfun Step0() = Step1()\nfun Step1() = Step2()\nfun Step2() = Step3()\nfun Step3() = Step4()\nfun Step4() = \"done\"\nfun wire() {\n    Module3(value = Step0())\n}";
    assert_eq!(recursive_dive(&[("App.kt", app)]), at("App.kt", 6, 4));
}

#[test]
fn recursive_deep_dive_stays_on_a_passed_through_parameter_nobody_wires() {
    let app =
        "fun Factory(input: String) = Unit\nfun Module(value: String) = Factory(input = value)";
    assert_eq!(recursive_dive(&[("App.kt", app)]), at("App.kt", 1, 44));
}

#[test]
fn recursive_deep_dive_lists_every_outer_wiring_when_a_pass_through_fans_out() {
    let app = "fun Factory(input: String) = Unit\nfun Module(value: String) = Factory(input = value)\nfun First() = \"first\"\nfun Second() = \"second\"\nfun wire() {\n    Module(value = First())\n    Module(value = Second())\n}";
    assert_eq!(recursive_dive(&[("App.kt", app)]), at("App.kt", 5, 19));
}

#[test]
fn recursive_deep_dive_stops_at_a_parameter_passed_back_to_itself() {
    let app = "fun Factory(input: String) = Unit\nfun Loop(value: String) {\n    Factory(input = value)\n    Loop(value = value)\n}";
    assert_eq!(recursive_dive(&[("App.kt", app)]), at("App.kt", 3, 17));
}

#[test]
fn recursive_deep_dive_hides_test_outer_wirings_at_each_level() {
    let main = format!(
        "{MODULE}{GATHER_INPUT}fun mainWire() {{\n    Module(gather = GatherInput(\"main\"))\n}}"
    );
    let test = "fun testWire() {\n    Module(gather = GatherInput(\"test\"))\n}";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", DIVE_FACTORY),
            ("Main.kt", &main),
            ("/project/src/test/kotlin/MainTest.kt", test)
        ]),
        at("Main.kt", 1, 4)
    );
}

#[test]
fn recursive_deep_dive_stays_on_the_argument_when_only_tests_wire_the_outer_parameter() {
    let main =
        "fun Factory(input: String) = Unit\nfun Module(value: String) = Factory(input = value)";
    let test = "fun testWire() {\n    Module(value = \"test\")\n}";
    assert_eq!(
        recursive_dive(&[
            ("Main.kt", main),
            ("/project/src/test/kotlin/MainTest.kt", test)
        ]),
        at("Main.kt", 1, 44)
    );
}

const STEP: &str = "fun Step(\n    input: String,\n    handler: (String) -> String = ::handle,\n) = Inner(\n    value = input,\n    callback = handler,\n)\n";
const INNER: &str = "fun Inner(\n    value: String,\n    callback: (String) -> String,\n) = callback(value.trim())\n";

#[test]
fn recursive_deep_dive_follows_a_function_value_passed_along_into_its_invocation() {
    assert_eq!(
        recursive_dive(&[
            ("Handle.kt", HANDLE),
            ("Step.kt", STEP),
            ("Inner.kt", INNER)
        ]),
        at("Inner.kt", 3, 13)
    );
}

#[test]
fn function_value_passed_along_is_not_followed_without_the_setting() {
    assert_eq!(
        dive(&[
            ("Handle.kt", HANDLE),
            ("Step.kt", STEP),
            ("Inner.kt", INNER)
        ]),
        None
    );
}

#[test]
fn recursive_deep_dive_follows_a_function_value_passed_along_by_position() {
    let step = "fun Step(handler: (String) -> String = ::handle) = Inner(\"x\", handler)\n";
    assert_eq!(
        recursive_dive(&[
            ("Handle.kt", HANDLE),
            ("Step.kt", step),
            ("Inner.kt", INNER)
        ]),
        at("Inner.kt", 3, 13)
    );
}

#[test]
fn recursive_deep_dive_stops_a_function_value_passed_back_and_forth() {
    let app = "fun Outer(handler: (String) -> String = ::handle): String = Inner(handler)\nfun Inner(callback: (String) -> String): String {\n    Outer(callback)\n    return callback(\"x\")\n}\n";
    assert_eq!(
        recursive_dive(&[("Handle.kt", HANDLE), ("App.kt", app)]),
        at("App.kt", 3, 20)
    );
}

#[test]
fn recursive_deep_dive_shares_the_depth_limit_between_a_passed_along_function_value_and_a_chain() {
    let app = "fun Outer(\n    handler: (String) -> String = ::handle,\n) = Inner(\n    callback = handler,\n)\nfun Inner(\n    callback: (String) -> String,\n) = callback(Step0())\nfun Step0() = Step1()\nfun Step1() = Step2()\nfun Step2() = Step3()\nfun Step3() = Step4()\nfun Step4() = Step5()\nfun Step5() = Step6()\nfun Step6() = \"done\"\nfun wire() {\n    Outer()\n}\n";
    assert_eq!(
        recursive_dive(&[("Handle.kt", HANDLE), ("App.kt", app)]),
        at("App.kt", 12, 4)
    );
}

#[test]
fn implicit_lambda_parameter_shadows_a_function_named_it() {
    let app = "fun it() = 99\nfun runIt(fs: List<() -> Int>) = fs.map { factory(it()) }";
    assert_eq!(
        dive(&[("Factory.kt", "fun factory(x: Int) = x\n"), ("App.kt", app)]),
        at("App.kt", 1, 50)
    );
}

#[test]
fn implicit_lambda_parameter_shadows_a_val_named_it() {
    let app = "fun gather(value: String): String = value\nval it = ::gather\nfun wire(inputs: List<(String) -> String>) = inputs.map { Factory(input = it) }";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 2, 74)
    );
}

#[test]
fn call_on_a_value_named_like_the_package_is_not_wired() {
    let app =
        "package b\n\nclass C {\n    fun factory(x: Int) = x\n}\n\nfun wire(a: C) = a.factory(7)\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", "package a\n\nfun factory(x: Int) = x\n"),
            ("App.kt", app)
        ]),
        None
    );
}

#[test]
fn explicit_import_of_another_factory_hides_the_same_package_one() {
    let decl = "package a\n\nfun factory(x: Int) = x";
    let call = "package a\n\nimport b.factory\n\nfun wire() = factory(7)";
    let other = "package b\n\nfun factory(x: Int) = x";
    assert!(wired(decl, "x", &[call, other]).is_empty());
}

#[test]
fn same_file_declaration_hides_a_star_imported_factory() {
    let decl = "package a\n\nfun factory(x: Int) = x";
    let call = "package c\n\nimport a.*\n\nfun factory(x: Int) = x\n\nfun wire() = factory(7)";
    assert!(wired(decl, "x", &[call]).is_empty());
}

#[test]
fn explicit_import_of_the_factory_wins_over_a_star_import() {
    let decl = "package a\n\nfun factory(x: Int) = x";
    let call = "package c\n\nimport a.factory\nimport b.*\n\nfun wire() = factory(7)";
    assert_eq!(wired(decl, "x", &[call]), ["7"]);
}

#[test]
fn local_declaration_hides_only_later_calls() {
    let decl = "fun factory(x: Int) = x";
    let call = "fun wire() {\n    factory(7)\n    val factory = { x: Int -> x }\n    factory(9)\n}";
    assert_eq!(wired(decl, "x", &[call]), ["7"]);
}

#[test]
fn local_val_does_not_hide_a_call_in_its_own_initializer() {
    let decl = "fun factory(x: Int) = x";
    let call = "fun wire() {\n    val factory = factory(7)\n}";
    assert_eq!(wired(decl, "x", &[call]), ["7"]);
}

#[test]
fn local_declaration_hides_only_later_invocations_of_a_function_value() {
    let step = "fun Step(handler: (String) -> String = ::handle) {\n    handler(\"a\")\n    val handler = { s: String -> s }\n    handler(\"b\")\n}";
    assert_eq!(wired(HANDLE, "value", &[step]), ["\"a\""]);
}

#[test]
fn local_function_hides_calls_inside_its_own_body() {
    let decl = "fun factory(x: Int) = x";
    let call = "fun wire() {\n    fun factory(x: Int): Int = if (x > 0) factory(x - 1) else 0\n}";
    assert!(wired(decl, "x", &[call]).is_empty());
}

#[test]
fn recursive_deep_dive_keeps_the_shortest_route_to_a_function_value() {
    let app = "fun start(p: (Int) -> Int = ::factory) {\n    join(p)\n    a(p)\n}\nfun a(p: (Int) -> Int) = b(p)\nfun b(p: (Int) -> Int) = c(p)\nfun c(p: (Int) -> Int) = d(p)\nfun d(p: (Int) -> Int) = join(p)\nfun join(p: (Int) -> Int) = leaf(p)\nfun leaf(p: (Int) -> Int) = p(7)\n";
    assert_eq!(
        recursive_dive(&[("Factory.kt", "fun factory(x: Int) = x\n"), ("App.kt", app)]),
        at("App.kt", 9, 30)
    );
}

#[test]
fn recursive_deep_dive_hides_a_function_value_handed_over_only_in_tests() {
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", "fun factory(x: Int) = x\n"),
            (
                "/project/src/test/kotlin/Entry.kt",
                "fun entry(p: (Int) -> Int = ::factory) = inner(p)\n"
            ),
            ("Inner.kt", "fun inner(q: (Int) -> Int) = q(7)\n")
        ]),
        None
    );
}

#[test]
fn recursive_deep_dive_keeps_a_function_value_handed_over_in_tests_and_production() {
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", "fun factory(x: Int) = x\n"),
            (
                "/project/src/integrationTest/kotlin/Entry.kt",
                "fun entry(p: (Int) -> Int = ::factory) = inner(p)\n"
            ),
            (
                "Main.kt",
                "fun main(p: (Int) -> Int = ::factory) = inner(p)\n"
            ),
            ("Inner.kt", "fun inner(q: (Int) -> Int) = q(7)\n")
        ]),
        at("Inner.kt", 0, 31)
    );
}

#[test]
fn recursive_deep_dive_looks_up_each_passed_through_parameter_once() {
    let mut app = String::new();
    for level in 1..=5 {
        let callee = if level == 1 {
            "factory".to_string()
        } else {
            format!("w{}", level - 1)
        };
        app += &format!(
            "fun w{level}(x: Int) {{\n{}}}\n",
            format!("    {callee}(x)\n").repeat(4)
        );
    }
    app += "fun wire() {\n    w5(1)\n}\n";
    let (opened, searches, _) = dive_counting(
        &[
            ("Factory.kt", "fun factory(x: Int) = x\n"),
            ("App.kt", &app),
        ],
        0,
        true,
    );
    assert_eq!(opened, at("App.kt", 31, 7));
    assert!(searches <= 10, "{searches} searches");
}

#[test]
fn imported_backticked_factory_is_wired() {
    let decl = "package a\n\nfun `build value`(x: Int) = x";
    let call = "package c\n\nimport a.`build value`\n\nfun wire() = `build value`(7)";
    assert_eq!(wired(decl, "x", &[call]), ["7"]);
    let qualified = "package c\n\nfun wire() = a.`build value`(8)";
    assert_eq!(wired(decl, "x", &[qualified]), ["8"]);
}

#[test]
fn call_with_explicit_type_arguments_is_wired() {
    let decl = "fun <T> factory(x: T) = x";
    let calls = "fun a() = factory<String>(\"ok\")\nfun b() = factory<String>(x = \"named\")\nfun c() = factory<Int>(1 + 2)";
    assert_eq!(wired(decl, "x", &[calls]), ["\"ok\"", "\"named\"", "1 + 2"]);
}

#[test]
fn function_not_taking_the_call_arguments_is_not_opened() {
    let own = "fun listOf(): List<Int> = emptyList()\n";
    let app = "fun wire() = factory(listOf(3))\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", "fun factory(x: List<Int>) = x\n"),
            ("Own.kt", own),
            ("App.kt", app)
        ]),
        at("App.kt", 0, 21)
    );
}

#[test]
fn function_taking_the_call_arguments_by_name_and_default_is_opened() {
    let own = "fun build(a: Int, b: Int = 0, vararg c: Int): List<Int> = emptyList()\n";
    let app = "fun wire() = factory(build(b = 1, a = 2))\n";
    assert_eq!(
        dive(&[
            ("Factory.kt", "fun factory(x: List<Int>) = x\n"),
            ("Own.kt", own),
            ("App.kt", app)
        ]),
        at("Own.kt", 0, 4)
    );
}

#[test]
fn production_call_does_not_open_a_test_function() {
    assert_eq!(
        dive(&[
            ("Factory.kt", "fun factory(x: List<Int>) = x\n"),
            (
                "/project/src/test/kotlin/Fixtures.kt",
                "fun listOf(x: Int): List<Int> = emptyList()\n"
            ),
            ("App.kt", "fun wire() = factory(listOf(3))\n")
        ]),
        at("App.kt", 0, 21)
    );
}

#[test]
fn production_call_is_not_wired_to_a_test_factory() {
    assert_eq!(
        dive(&[
            (
                "/project/src/test/kotlin/Factory.kt",
                "fun factory(x: Int) = x\n"
            ),
            ("App.kt", "fun wire() = factory(3)\n")
        ]),
        None
    );
}

#[test]
fn imported_function_not_taking_the_call_does_not_hide_the_factory() {
    let decl = "package a\n\nfun factory(x: Int) = x";
    let call = "package a\n\nimport b.factory\n\nfun wire() = factory(7)";
    let other = "package b\n\nfun factory() = 0";
    assert_eq!(wired(decl, "x", &[call, other]), ["7"]);
}

#[test]
fn imported_class_constructed_under_the_factory_name_hides_the_factory() {
    let decl = "package a\n\nfun make(x: Int) = x";
    let call = "package a\n\nimport b.Model as make\n\nfun wire() = make(42)";
    let model = "package b\n\nclass Model(val x: Int)";
    assert!(wired(decl, "x", &[call, model]).is_empty());
    let interface = "package b\n\ninterface Model";
    assert_eq!(wired(decl, "x", &[call, interface]), ["42"]);
    let secondary = "package b\n\nclass Model {\n    constructor(name: String, x: Int)\n}";
    assert_eq!(wired(decl, "x", &[call, secondary]), ["42"]);
}

#[test]
fn recursive_deep_dive_follows_a_function_value_handed_to_a_package_qualified_function() {
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", "package a\n\nfun handle(x: Int) = x\n"),
            (
                "Step.kt",
                "package a\n\nfun step(p: (Int) -> Int = ::handle) = b.inner(p)\n"
            ),
            (
                "Inner.kt",
                "package b\n\nfun inner(p: (Int) -> Int) = p(7)\n"
            )
        ]),
        at("Inner.kt", 2, 31)
    );
}

#[test]
fn default_reference_wires_only_the_overload_its_function_type_takes() {
    let handle = "fun handle(x: Int, y: Int) = x + y\nfun handle(s: String) = s\n";
    let step = "fun step(p: (String) -> String = ::handle) = p(\"false\")\n";
    assert!(wired(handle, "x", &[step]).is_empty());
    assert_eq!(wired(handle, "s", &[step]), ["\"false\""]);
    let receiver = "fun step(p: Int.(Int) -> Int = ::handle) = 1.p(2)\n";
    assert!(wired(handle, "s", &[receiver]).is_empty());
    let alias = "fun step(p: Handler = ::handle) = p(\"false\")\n";
    assert!(wired(handle, "s", &[alias]).is_empty());
}

#[test]
fn recursive_deep_dive_stops_at_a_function_returning_a_lambda_with_a_receiver() {
    let app = "class C {\n    fun value() = \"member\"\n}\nfun value() = \"top\"\nfun provider(): C.() -> String = { value() }\nfun wire() = factory(provider())\n";
    assert_eq!(
        recursive_dive(&[
            ("Factory.kt", "fun factory(x: C.() -> String) = x\n"),
            ("App.kt", app)
        ]),
        at("App.kt", 4, 4)
    );
}

#[test]
fn val_holding_a_lambda_with_a_receiver_stays_on_the_argument() {
    let app = "class C {\n    fun value() = \"member\"\n}\nfun value() = \"top\"\nval provider: C.() -> String = { value() }\nfun wire() = factory(provider)\n";
    assert_eq!(
        dive(&[("Factory.kt", "fun factory(x: Any) = x\n"), ("App.kt", app)]),
        at("App.kt", 5, 21)
    );
}

#[test]
fn overridable_property_initializer_is_not_followed() {
    for modifier in ["open", "override"] {
        let app = format!(
            "fun top(): (String) -> String = {{ it }}\nopen class Base {{\n    {modifier} val x = top()\n    fun wire() = Factory(input = x)\n}}\n"
        );
        assert_eq!(
            dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", &app)]),
            at("App.kt", 3, 33),
            "{modifier}"
        );
    }
    let app = "fun top(): (String) -> String = { it }\nopen class Base {\n    final override val x = top()\n    fun wire() = Factory(input = x)\n}\n";
    assert_eq!(
        dive(&[("Factory.kt", DIVE_FACTORY), ("App.kt", app)]),
        at("App.kt", 0, 4)
    );
}

#[test]
fn call_reaching_an_inherited_member_is_not_wired() {
    let decl = "fun factory(x: Int) = x";
    let call = "open class Base {\n    fun factory(x: Int) = x\n}\nclass Wiring : Base() {\n    fun wire() = factory(73)\n}\nfun top() = factory(74)";
    assert_eq!(wired(decl, "x", &[call]), ["74"]);
    let extension =
        "fun Base.factory(x: Int) = x\nfun Base.wire() = factory(75)\nfun top() = factory(76)";
    assert_eq!(wired(decl, "x", &[extension]), ["76"]);
    let unrelated = "class Wiring : Base() {\n    fun wire() = factory(77)\n}";
    assert_eq!(wired(decl, "x", &[unrelated]), ["77"]);
}

#[test]
fn gutter_click_ignores_a_call_reaching_an_inherited_member_in_the_same_file() {
    let app = "fun factory(x: Int) = x\nopen class Base {\n    fun factory(x: Int) = x\n}\nclass Wiring : Base() {\n    fun wire() = factory(73)\n}\n";
    assert_eq!(dive(&[("App.kt", app)]), None);
}

#[test]
fn types_from_different_packages_differ() {
    assert!(!same_type("b.Widget", "a.Widget"));
    assert!(same_type("b.Widget", "Widget"));
    assert!(same_type(
        "Map<kotlin.String, a.b.Widget?>",
        "Map<String, a.b.Widget?>"
    ));
    assert!(!same_type("List<b.Widget>", "List<a.Widget>"));
    assert!(same_type("Outer.Inner", "a.Outer.Inner"));
}

#[test]
fn factory_parameter_types_are_qualified_by_explicit_imports() {
    let mut parser = Wiring::default().parser;
    let src = "package f\nimport a.Widget\nimport c.Gadget as G\nfun factory(x: List<Widget>, y: G, z: b.Widget) = x\n";
    let tree = parser.parse(src, None).unwrap();
    let fun = factories(tree.root_node(), src, "F.kt").pop().unwrap();
    assert_eq!(
        fun.params
            .iter()
            .map(|p| fun.qualified_type(p.type_text))
            .collect::<Vec<_>>(),
        ["List<a.Widget>", "c.Gadget", "b.Widget"]
    );
}

#[test]
fn recursive_deep_dive_keeps_one_target_per_location_at_each_level() {
    let mut app = String::new();
    for level in 1..=5 {
        let callee = if level == 1 {
            "factory".to_string()
        } else {
            format!("w{}", level - 1)
        };
        app += &format!(
            "fun w{level}(x: Int) {{\n{}}}\n",
            format!("    {callee}(x)\n").repeat(8)
        );
    }
    app += "fun wire() {\n    w5(1)\n}\n";
    let mock = MockHost::install();
    let factory = "/project/src/main/kotlin/Factory.kt";
    let app_path = "/project/src/main/kotlin/App.kt";
    let files = [
        (factory, "fun factory(x: Int) = x\n".to_string()),
        (app_path, app),
    ];
    for (path, src) in &files {
        mock.add_file(path, src);
    }
    mock.on_search(move |query, _| {
        Ok(TextSearch {
            matches: files
                .iter()
                .filter(|(_, src)| src.contains(&query.pattern))
                .map(|(path, _)| TextMatch {
                    location: Location {
                        path: path.to_string(),
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                    },
                    line: String::new(),
                })
                .collect(),
            limit_hit: false,
        })
    });
    let mut plugin = Wiring::default();
    let project = mock.invocation().project().unwrap();
    let (targets, _) = plugin
        .wirings(
            &project,
            factory,
            Position::new(0, 12),
            "factory",
            "x",
            MAX_HOPS,
            &mut ReceiverCache::default(),
        )
        .unwrap();
    let mut memo = Memo::default();
    for target in targets {
        plugin.expand(&project, target, MAX_HOPS, &BTreeSet::new(), &mut memo);
    }
    assert!(!memo.expansions.is_empty());
    assert!(
        memo.expansions
            .values()
            .flatten()
            .all(|expanded| expanded.len() == 1)
    );
}

#[test]
fn default_passing_another_parameter_takes_that_argument_of_each_call() {
    let decl = "fun handle(x: Int, y: Int = x) = x + y";
    let calls = "fun a() = handle(99, 42)\nfun b() = handle(7)";
    assert_eq!(wired(decl, "y", &[calls]), ["42", "7"]);
    let chained = "fun handle(x: Int, y: Int = x, z: Int = y) = x + y + z";
    assert_eq!(
        wired(
            chained,
            "z",
            &["fun c() = handle(5)\nfun d() = handle(5, 6)"]
        ),
        ["5", "6"]
    );
}

fn recursive_rows(files: &[(&str, &str)]) -> Vec<(String, u32, u32)> {
    let mut rows = vec![];
    for i in 0.. {
        let mock = MockHost::install();
        mock.set_setting("recursiveDeepDive", "true");
        let files = files
            .iter()
            .map(|(path, src)| (format!("/project/src/main/kotlin/{path}"), src.to_string()))
            .collect::<Vec<_>>();
        for (path, src) in &files {
            mock.add_file(path, src);
        }
        let (decl_path, decl) = files[0].clone();
        mock.on_search(move |query, _| {
            Ok(TextSearch {
                matches: files
                    .iter()
                    .filter(|(_, src)| src.contains(&query.pattern))
                    .map(|(path, _)| TextMatch {
                        location: Location {
                            path: path.clone(),
                            range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                        },
                        line: String::new(),
                    })
                    .collect(),
                limit_hit: false,
            })
        });
        let mut plugin = Wiring::default();
        let action = plugin
            .gutter_actions(&Document {
                path: decl_path,
                language: "kotlin".into(),
                version: 1,
                text: decl,
            })
            .remove(0);
        mock.answer_next_prompt(Some(&[&i.to_string()]));
        if plugin
            .run_command("navigate", &mock.invocation(), action.argument.as_deref())
            .is_err()
        {
            break;
        }
        let opened = mock.opened_locations().pop().unwrap();
        if rows.contains(&opened) {
            break;
        }
        rows.push(opened);
    }
    rows
}

#[test]
fn recursive_deep_dive_takes_a_passed_along_argument_from_the_call_that_handed_the_value_over() {
    let app = "fun step(p: (Int) -> Int = ::handle) = inner(7, p)\nfun other(x: Int) = x\nfun unrelated() = inner(99, ::other)\nfun inner(x: Int, p: (Int) -> Int) = p(x)\n";
    assert_eq!(
        recursive_rows(&[("Handle.kt", "fun handle(x: Int) = x\n"), ("App.kt", app)]),
        [at("App.kt", 0, 45).unwrap()]
    );
}

#[test]
fn recursive_deep_dive_keeps_each_route_handing_the_value_to_the_same_function() {
    let app = "fun one(p: (Int) -> Int = ::handle) = inner(7, p)\nfun two(p: (Int) -> Int = ::handle) = inner(8, p)\nfun inner(x: Int, p: (Int) -> Int) = p(x)\n";
    assert_eq!(
        recursive_rows(&[("Handle.kt", "fun handle(x: Int) = x\n"), ("App.kt", app)]),
        [at("App.kt", 0, 44).unwrap(), at("App.kt", 1, 44).unwrap()]
    );
}

#[test]
fn recursive_deep_dive_takes_a_passed_along_argument_back_through_every_handoff() {
    let app = "fun step(p: (Int) -> Int = ::handle) = middle(5, p)\nfun middle(y: Int, q: (Int) -> Int) = inner(y, q)\nfun inner(x: Int, p: (Int) -> Int) = p(x)\nfun unrelated() = middle(98, ::handle)\nfun other() = inner(99, ::handle)\n";
    assert_eq!(
        recursive_rows(&[("Handle.kt", "fun handle(x: Int) = x\n"), ("App.kt", app)]),
        [at("App.kt", 0, 46).unwrap()]
    );
}

#[test]
fn handoff_tracks_the_exact_invocation() {
    let handle = "fun handle(x: Int) = x\n";
    let nested = "fun step(p: (Int) -> Int = ::handle) = inner(7, p)(99)\nfun inner(x: Int, p: (Int) -> Int = { it }): (Int) -> Int = { p(x) }\n";
    assert_eq!(
        recursive_dive(&[("Handle.kt", handle), ("App.kt", nested)]),
        at("App.kt", 0, 45)
    );
}

#[test]
fn handoff_includes_the_trailing_lambda() {
    let app = "fun step(p: (Int) -> Int = ::handle) = inner(p) { 7 }\nfun inner(p: (Int) -> Int, v: () -> Int) = p(7)\n";
    assert_eq!(
        recursive_dive(&[("Handle.kt", "fun handle(x: Int) = x"), ("App.kt", app)]),
        at("App.kt", 1, 45)
    );
}

#[test]
fn forwarded_default_keeps_the_lambda_receiver() {
    let decl = "fun factory(f: C.() -> String, y: Any = f) = y";
    let app = "class C { fun value() = \"member\" }\nfun value() = \"top\"\nfun wire() = factory({ value() })";
    assert_eq!(
        dive_from(&[("Factory.kt", decl), ("App.kt", app)], 1),
        at("App.kt", 2, 21)
    );
}

#[test]
fn forwarded_default_keeps_the_vararg_array() {
    assert_eq!(
        wired(
            "fun f(vararg xs: Int, y: IntArray = xs) = y",
            "y",
            &["fun wire() = f(1, 2)"]
        ),
        ["xs"]
    );
}

#[test]
fn qualified_subtypes_keep_a_possible_overload() {
    let mock = MockHost::install().with_capabilities(&["project.read", "lsp:kotlin-lsp"]);
    mock.set_language_server_response(
        "kotlin-lsp",
        "intellij/expressionType",
        &DATABASE_TYPE.replace("Database", "b.Widget"),
    );
    mock.add_file("A.kt", "package a\nopen class Widget");
    mock.add_file("B.kt", "package b\nclass Widget : a.Widget()");
    let rivals = Rivals {
        args: vec![(Position::new(4, 16), Position::new(4, 24))],
        chosen: vec!["a.Widget".into()],
        others: vec![vec!["Any".into()]],
    };
    let project = mock.invocation().project().unwrap();
    assert!(rivals.fits(&project, APP_PATH));
    let exact_rival = Rivals {
        others: vec![vec!["b.Widget".into()]],
        ..rivals
    };
    assert!(!exact_rival.fits(&project, APP_PATH));
}

#[test]
fn incomplete_import_lookup_hides_the_factory() {
    let mock = MockHost::install();
    mock.on_search(|_, _| {
        Ok(TextSearch {
            matches: vec![],
            limit_hit: true,
        })
    });
    assert!(Wiring::default().imported_takes(
        &mock.invocation().project().unwrap(),
        "b.Model",
        APP_PATH,
        None,
        true,
        &kotlin::CallScope::default()
    ));
}

#[test]
fn explicit_type_arguments_select_only_matching_generic_arity() {
    let decl = "fun factory(plain: Int) = plain\nfun <T> factory(one: T) = one\nfun <A,B> factory(two: A) = two";
    let calls = ["fun a() = factory<Int>(7)\nfun b() = factory<Int,String>(9)"];
    assert!(wired(decl, "plain", &calls).is_empty());
    assert_eq!(wired(decl, "one", &calls), ["7"]);
    assert_eq!(wired(decl, "two", &calls), ["9"]);
}

#[test]
fn value_qualifiers_block_package_handoffs() {
    let handle = "package a\nfun handle(x: Int) = x";
    let inner = "package b\nfun inner(p: (Int) -> Int) = p(99)";
    for (import, value) in [
        ("import vals.b", "package vals\nobject b"),
        (
            "import vals.*",
            "package vals\nobject b {\n fun inner(p: (Int) -> Int) = p(11)\n}",
        ),
        ("", "package a\nclass b"),
        ("", "package a\nval b = Owner()"),
    ] {
        let step =
            format!("package a\n{import}\nfun step(p: (Int) -> Int = ::handle) = b.inner(p)");
        assert_eq!(
            recursive_dive(&[
                ("Handle.kt", handle),
                ("Step.kt", &step),
                ("Inner.kt", inner),
                ("Value.kt", value)
            ]),
            None
        );
    }
}

#[test]
fn private_factory_finds_local_arguments_without_a_project_search() {
    let app = "private fun build(x: Int) = x\nfun wire() = build(7)";
    assert_eq!(
        dive_counting(&[("App.kt", app)], 0, false),
        (at("App.kt", 1, 19), 0, 3)
    );
}

#[test]
fn comparison_syntax_requires_a_plausible_type_and_an_unshadowed_factory() {
    let decl = "fun <T> factory(x: T) = x";
    let calls = "fun check() = factory < true > (false)\nfun nil() = factory < null > (false)\nfun other(b: Boolean) = factory < b > (false)";
    assert!(wired(decl, "x", &[calls]).is_empty());
    assert_eq!(
        dive(&[
            ("F.kt", decl),
            ("V.kt", "val factory = false"),
            ("Call.kt", "fun check() = factory < Boolean > (false)")
        ]),
        None
    );
}

#[test]
fn comparison_syntax_accepts_qualified_types_and_comments() {
    let decl = "fun <T> factory(x: T) = x";
    let calls = "fun a() = factory<kotlin.Int>(1)\nfun b() = factory<Int>(/* why */ 2)\nfun c() = factory<List<Int?>>(listOf(3))";
    assert_eq!(wired(decl, "x", &[calls]), ["1", "2", "listOf(3)"]);
}

#[test]
fn imported_classes_hide_only_calls_they_can_take() {
    let decl = "package a\nfun make(x: Any) = x";
    let call = "package a\nimport b.Model as make\nfun wire() = make(42)";
    for model in [
        "annotation class Model(val x: Int)",
        "interface Model {\n companion object {\n operator fun invoke(x: Int) = x\n }\n}",
        "class Model private constructor() {\n companion object {\n operator fun invoke(x: Int) = x\n }\n}",
    ] {
        assert!(
            wired(decl, "x", &[call, &format!("package b\n{model}")]).is_empty(),
            "{model}"
        );
    }
    assert_eq!(
        wired(
            decl,
            "x",
            &[call, "package b\nclass Model private constructor(x: Int)"]
        ),
        ["42"]
    );
    assert!(
        wired(
            "package a\nfun make(x: () -> Int) = x",
            "x",
            &[
                "package a\nimport b.Task as make\nfun wire() = make { 42 }",
                "package b\nfun interface Task {\n fun run(): Int\n}"
            ]
        )
        .is_empty()
    );
}

#[test]
fn explicit_import_competes_with_applicable_lower_tiers() {
    let app =
        "package a\nimport b.other as make\nfun make(x: Int) = x\nfun wire() = factory(make(42))";
    let factory = "package a\nfun factory(x: Any) = x";
    for (other, place) in [
        ("fun other(x: String) = x", at("App.kt", 3, 21)),
        ("fun other() = 0", at("App.kt", 2, 4)),
    ] {
        assert_eq!(
            dive(&[
                ("Factory.kt", factory),
                ("App.kt", app),
                ("Other.kt", &format!("package b\n{other}"))
            ]),
            place
        );
    }
}

#[test]
fn typed_default_reference_distinguishes_overloads_and_inapplicable_imports() {
    let handle = "package a\nfun handle(number: Int) = number\nfun handle(word: String) = word";
    let step =
        "package a\nimport b.handle\nfun step(p: (name: String) -> String = ::handle) = p(\"no\")";
    let other = "package b\nfun handle() = 0";
    assert!(wired(handle, "number", &[step, other]).is_empty());
    assert_eq!(wired(handle, "word", &[step, other]), ["\"no\""]);
    let plain = "package a\nfun step(p: (String) -> String = ::handle) = p(\"no\")";
    assert!(wired(handle, "number", &[plain]).is_empty());
}

#[test]
fn repeated_function_value_handoffs_share_declaration_searches() {
    let mut app = String::new();
    for level in 0..5 {
        let default = if level == 0 { " = ::handle" } else { "" };
        app += &format!(
            "fun w{level}(p: (Int) -> Int{default}) {{\n{}}}\n",
            format!("    w{}(p)\n", level + 1).repeat(4)
        );
    }
    app += "fun w5(p: (Int) -> Int) = p(7)\n";
    let (opened, searches, parses) = dive_counting(
        &[("Handle.kt", "fun handle(x: Int) = x"), ("App.kt", &app)],
        0,
        true,
    );
    assert_eq!(opened, at("App.kt", 30, 28));
    assert!(parses <= 32, "{parses} parses");
    assert!(searches <= 10, "{searches} searches");
}

#[test]
fn implicit_members_must_be_reachable_from_the_receiver() {
    let decl = "package a\nfun factory(x: Int) = x";
    let real = "package a\nimport model.Base as Parent\nclass Real : Parent() {\n fun setup() = factory(7)\n}";
    let base = "package model\nopen class Base : Root()";
    let fake = "package a\nclass Fake {\n fun factory(x: Int) = x\n}";
    let files = [
        ("F.kt", decl),
        ("Real.kt", real),
        ("Base.kt", base),
        ("/project/src/test/kotlin/Fake.kt", fake),
    ];
    assert_eq!(dive(&files), at("Real.kt", 3, 23));
    assert_eq!(
        dive(&[files[0], files[1], files[2], ("Fake.kt", fake)]),
        at("Real.kt", 3, 23)
    );
    let inherited = "package model\nopen class Root {\n fun factory(x: Int) = x\n}";
    assert_eq!(
        dive(&[files[0], files[1], files[2], ("Root.kt", inherited)]),
        None
    );
}

#[test]
fn declared_lambda_receiver_hides_its_members() {
    let decl = "package a\nfun factory(x: Int) = x";
    let call =
        "package a\nimport model.C as Config\nval configure: Config.() -> Int = { factory(73) }";
    let model = "package model\nclass C {\n fun factory(x: Int) = x\n}";
    assert_eq!(
        dive(&[("F.kt", decl), ("App.kt", call), ("C.kt", model)]),
        None
    );
}

#[test]
fn an_object_can_be_an_explicit_type_argument() {
    let app = "fun <T> factory(x: T) = x\nobject Model\nfun wire() = factory<Model>(Model)";
    assert_eq!(dive(&[("App.kt", app)]), at("App.kt", 2, 28));
}

#[test]
fn a_later_shorter_handoff_leaves_more_hops_for_the_argument() {
    let app = "fun start(p: (Int) -> Int = ::factory) {\n a(p)\n join(p)\n}\nfun a(p: (Int) -> Int) = b(p)\nfun b(p: (Int) -> Int) = c(p)\nfun c(p: (Int) -> Int) = join(p)\nfun join(p: (Int) -> Int) = p(impl())\nfun impl() = impl2()\nfun impl2() = impl3()\nfun impl3() = impl4()\nfun impl4() = 7";
    assert_eq!(
        recursive_dive(&[("F.kt", "fun factory(x: Int) = x"), ("App.kt", app)]),
        at("App.kt", 11, 4)
    );
}

#[test]
fn a_library_import_can_hide_a_project_factory() {
    let app = "package a\nimport kotlin.math.abs as factory\nfun wire() = factory(-7)";
    assert_eq!(
        dive(&[
            ("F.kt", "package a\nfun factory(x: Int) = x"),
            ("App.kt", app)
        ]),
        None
    );
}

#[test]
fn explicit_type_arguments_can_skip_a_non_generic_import() {
    let app = "package a\nimport b.factory\nfun wire() = factory<Int>(7)";
    assert_eq!(
        dive(&[
            ("F.kt", "package a\nfun <T> factory(x: T) = x"),
            ("App.kt", app),
            ("B.kt", "package b\nfun factory(x: Int) = x")
        ]),
        at("App.kt", 2, 26)
    );
}

#[test]
fn an_imported_factory_yields_to_a_possible_lower_tier_call() {
    let other = "package b\nfun other(x: String) = x";
    let app = "package a\nimport b.other as make\nfun wire() = make(42)";
    for (local, expected) in [
        ("fun make(n: Int) = n", None),
        ("fun make() = 0", at("App.kt", 2, 18)),
    ] {
        let arg = if expected.is_none() {
            app.to_owned()
        } else {
            app.replace("42", "\"ok\"")
        };
        assert_eq!(
            dive(&[
                ("Other.kt", other),
                ("App.kt", &arg),
                ("Local.kt", &format!("package a\n{local}"))
            ]),
            expected
        );
    }
}

#[test]
fn a_typed_reference_requires_a_compatible_return_type() {
    let step = "fun step(p: (String) -> String = ::handle) = p(\"s\")";
    for specific in [
        "fun handle(word: String): Int = word.length",
        "fun handle(word: String) = size(word)\nfun size(x: String) = x.length",
    ] {
        let decl = format!("{specific}\nfun handle(value: Any): String = value.toString()");
        assert!(wired(&decl, "word", &[step]).is_empty());
    }
}

#[test]
fn imported_classes_can_take_calls_from_their_own_scope_or_via_companion_extensions() {
    let factory = "package b\nfun make(x: Int) = x";
    let model = "package b\nimport b.Model as make\nclass Model private constructor(val x: Int) {\n companion object {\n fun wire() = make(7)\n }\n}";
    assert_eq!(dive(&[("F.kt", factory), ("Model.kt", model)]), None);
    let outside = "package b\nimport b.Model as make\nfun wire() = make(8)";
    let extension = "package ext\nimport b.Model\noperator fun Model.Companion.invoke(x: Int) = x";
    let zero = "package b\nclass Model {\n companion object {}\n}";
    let app = outside.replace("fun wire", "import ext.invoke\nfun wire");
    assert_eq!(
        dive(&[
            ("F.kt", factory),
            ("Model.kt", zero),
            ("App.kt", &app),
            ("Ext.kt", extension)
        ]),
        None
    );
    assert_eq!(
        dive(&[
            ("F.kt", factory),
            ("Model.kt", zero),
            ("App.kt", outside),
            ("Ext.kt", extension)
        ]),
        at("App.kt", 2, 18)
    );
}

#[test]
fn receiver_searches_and_parses_are_shared_across_callers() {
    let mut sources = vec![
        ("F.kt".to_string(), "fun factory(x: Int) = x".to_string()),
        ("Base.kt".to_string(), "class Base".to_string()),
    ];
    for i in 0..64 {
        sources.push((
            format!("W{i:02}.kt"),
            format!("fun Base.wire{i}() = factory({i})"),
        ));
    }
    let files = sources
        .iter()
        .map(|(path, src)| (path.as_str(), src.as_str()))
        .collect::<Vec<_>>();
    let (opened, searches, parses) = dive_counting(&files, 0, false);
    assert_eq!(opened, at("W00.kt", 0, 27));
    assert!(
        searches <= 2 && parses <= 134,
        "{searches} searches, {parses} parses"
    );
}

#[test]
fn cached_receiver_extensions_keep_their_file_visibility() {
    let files = [
        ("F.kt", "fun factory(x: Int) = x"),
        ("Base.kt", "class Base"),
        (
            "A.kt",
            "private fun Base.factory(x: Int) = x\nfun Base.one() = factory(1)",
        ),
        ("B.kt", "fun Base.two() = factory(2)"),
    ];
    assert_eq!(dive(&files), at("B.kt", 0, 25));
}

#[test]
fn implicit_receiver_members_cover_bounds_nested_classes_and_constructor_properties() {
    let factory = "package a\nfun factory(x: Int) = x";
    for (owner, receiver) in [
        (
            "open class Owner {\n fun factory(x: Int) = x\n}",
            "fun <T : Owner> T.wire()",
        ),
        (
            "class Outer {\n class Nested {\n fun factory(x: Int) = x\n }\n}",
            "fun Outer.Nested.wire()",
        ),
        ("class Owner(val factory: (Int) -> Int)", "fun Owner.wire()"),
        (
            "open class Owner(var factory: (Int) -> Int)\nclass Child : Owner({ it })",
            "fun Child.wire()",
        ),
    ] {
        let call = format!("package a\nimport model.*\n{receiver} = factory(7)");
        let owner = format!("package model\n{owner}");
        assert_eq!(
            dive(&[("F.kt", factory), ("App.kt", &call), ("Owner.kt", &owner)]),
            None,
            "{receiver}"
        );
    }
    let owner = "package a\nclass Outer {\n class Nested(factory: (Int) -> Int)\n}";
    let call = "package a\nfun Outer.Nested.wire() = factory(7)";
    assert_eq!(
        dive(&[("F.kt", factory), ("App.kt", call), ("Owner.kt", owner)]),
        at("App.kt", 1, 34)
    );
}
