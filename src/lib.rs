use openidea_plugin::language_features::{Document, GutterAction, LanguageFeatures};
use openidea_plugin::{
    Error, Invocation, NotificationLevel, PickItem, Plugin, Position, Project, TextQuery, host,
    register_plugin,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tree_sitter::Parser;

mod kotlin;
use kotlin::{
    Callee, Handoff, Lookup, Rivals, Shape, Target, argument_for, callables, chained, collect,
    factories, handed_over, slots, takes, top_level_declarations,
};

struct Wiring {
    parser: Parser,
    #[cfg(test)]
    parses: usize,
}

impl Default for Wiring {
    fn default() -> Self {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
            .expect("compatible Kotlin grammar");
        Self {
            parser,
            #[cfg(test)]
            parses: 0,
        }
    }
}

impl LanguageFeatures for Wiring {
    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        let Some(tree) = self.parse(&doc.text) else {
            return vec![];
        };
        let mut actions = Vec::new();
        for fun in factories(tree.root_node(), &doc.text, &doc.path) {
            for p in fun.params.into_iter().filter(|p| !p.vararg) {
                let pos = p.position;
                actions.push(GutterAction {
                    line: pos.line,
                    icon: Some("navigate".into()),
                    tooltip: "Navigate to factory wiring argument".into(),
                    command: "navigate".into(),
                    argument: Some(
                        serde_json::json!([doc.path, pos.line, pos.character, fun.name, p.name])
                            .to_string(),
                    ),
                });
            }
        }
        actions
    }
}

type Place = (String, u32, u32);

type Parameter = (String, kotlin::Outer);

/// What one click has already worked out: the wirings of a parameter within a budget, and the
/// expansion of a parameter at a hop count along a route.
#[derive(Default)]
struct Memo {
    receivers: ReceiverCache,
    wirings: BTreeMap<(Parameter, usize), Vec<(bool, Target)>>,
    expansions: BTreeMap<(Parameter, usize, BTreeSet<Parameter>), Option<Vec<(bool, Target)>>>,
}

#[derive(Default)]
struct ReceiverCache {
    paths: HashMap<String, Option<BTreeSet<String>>>,
    files: HashMap<String, Option<kotlin::ReceiverFacts>>,
}

type Receiving = (Place, kotlin::Arg);

/// Declaration and subtree results shared by handoffs in one wiring search.
#[derive(Default)]
struct HandoffMemo {
    declarations: HashMap<(Callee, String), Option<Place>>,
    targets: BTreeMap<(Receiving, BTreeSet<Receiving>), Vec<Target>>,
}

const MAX_HOPS: usize = 5;

impl Wiring {
    fn parse(&mut self, src: &str) -> Option<tree_sitter::Tree> {
        #[cfg(test)]
        {
            self.parses += 1;
        }
        self.parser.parse(src, None)
    }

    /// The function a callee names, followed through up to `hops` functions that hand over to
    /// another one, stopping where the chain comes back to a function it already passed.
    fn implementation(
        &mut self,
        project: &Project,
        callee: &Callee,
        from: &str,
        hops: usize,
    ) -> Option<Place> {
        let mut place = self.declaration(project, callee, from)?;
        let mut visited = BTreeSet::from([place.clone()]);
        for _ in 0..hops {
            let Some(next) = project
                .read_file(&place.0)
                .ok()
                .and_then(|src| {
                    let tree = self.parse(&src)?;
                    chained(tree.root_node(), &src, Position::new(place.1, place.2))
                })
                .and_then(|callee| self.declaration(project, &callee, &place.0))
            else {
                break;
            };
            place = next;
            if !visited.insert(place.clone()) {
                break;
            }
        }
        Some(place)
    }

    /// Whether an import names a project top-level declaration, visible from a file, that a call of
    /// this shape, or a reference without one, may bind to.
    fn imported_takes(
        &mut self,
        project: &Project,
        qualified: &str,
        from: &str,
        shape: Option<&Shape>,
        explicit: bool,
        scope: &kotlin::CallScope,
    ) -> bool {
        let (package, name) = qualified.rsplit_once('.').unwrap_or(("", qualified));
        let Ok(paths) = candidate_paths(project, name) else {
            return true;
        };
        let Ok(root) = project.root() else {
            return true;
        };
        let mut declared = false;
        let applicable = paths.into_iter().any(|path| {
            if !sees(from, &path, &root) {
                return false;
            }
            let Ok(src) = project.read_file(&path) else {
                return true;
            };
            let Some(tree) = self.parse(&src) else {
                return true;
            };
            top_level_declarations(tree.root_node(), &src)
                .iter()
                .any(|d| {
                    if d.package != package || d.name != name {
                        return false;
                    }
                    declared = true;
                    (!d.private || path == from)
                        && takes(
                            callables(tree.root_node(), &src, d.position, scope).as_deref(),
                            shape,
                        )
                })
        });
        applicable || explicit && !declared
    }

    /// Whether a visible value or classifier may own the first segment of a qualified name.
    fn package_value(&mut self, project: &Project, package: &str, name: &str, from: &str) -> bool {
        let mut lookup = || -> Option<bool> {
            let root = project.root().ok()?;
            for path in candidate_paths(project, name).ok()? {
                if !sees(from, &path, &root) {
                    continue;
                }
                let src = project.read_file(&path).ok()?;
                let tree = self.parse(&src)?;
                if top_level_declarations(tree.root_node(), &src)
                    .iter()
                    .any(|d| {
                        !d.function
                            && d.package == package
                            && d.name == name
                            && (!d.private || path == from)
                    })
                {
                    return Some(true);
                }
            }
            Some(false)
        };
        lookup().unwrap_or(true)
    }

    /// The project top-level function a callee names, when the first lookup tier that finds a
    /// declaration visible from the caller's file finds exactly that one function.
    fn declaration(&mut self, project: &Project, callee: &Callee, from: &str) -> Option<Place> {
        if let Some((package, name)) = &callee.qualifier_guard
            && self.package_value(project, package, name, from)
        {
            return None;
        }
        let names = callee
            .tiers
            .iter()
            .flatten()
            .map(|(_, name)| name.as_str())
            .collect::<BTreeSet<_>>();
        let mut found = BTreeSet::new();
        let root = project.root().ok()?;
        for name in names {
            for path in candidate_paths(project, name).ok()? {
                if !sees(from, &path, &root) {
                    continue;
                }
                let src = project.read_file(&path).ok()?;
                let tree = self.parse(&src)?;
                let functions = factories(tree.root_node(), &src, &path);
                for d in top_level_declarations(tree.root_node(), &src) {
                    if d.private && path != from {
                        continue;
                    }
                    let fits = callee.shape.as_ref().is_none_or(|shape| {
                        functions
                            .iter()
                            .find(|f| f.at == d.position)
                            .is_none_or(|f| {
                                f.takes_types(shape.type_arguments) && shape.fits(&slots(&f.params))
                            })
                    });
                    found.insert((
                        d.package.to_owned(),
                        d.name.to_owned(),
                        (path.clone(), d.position.line, d.position.character),
                        d.function,
                        fits,
                    ));
                }
            }
        }
        for (index, tier) in callee.tiers.iter().enumerate() {
            let matching = found
                .iter()
                .filter(|(package, name, ..)| tier.iter().any(|(p, n)| p == package && n == name))
                .collect::<Vec<_>>();
            if index == 0 && callee.explicit_import {
                if tier.iter().any(|(p, n)| {
                    !matching
                        .iter()
                        .any(|(package, name, ..)| p == package && n == name)
                }) {
                    return None;
                }
                if matching.iter().any(|(_, _, _, _, fits)| *fits)
                    && found.iter().any(|(package, name, _, _, fits)| {
                        *fits
                            && !tier.iter().any(|(p, n)| p == package && n == name)
                            && callee.tiers[1..]
                                .iter()
                                .flatten()
                                .any(|(p, n)| p == package && n == name)
                    })
                {
                    return None;
                }
            }
            if matching
                .iter()
                .all(|(_, _, _, function, fits)| *function && !fits)
            {
                continue;
            }
            return match matching.as_slice() {
                [(_, _, place, true, true)] => Some(place.clone()),
                _ => None,
            };
        }
        None
    }

    /// The arguments wired to a factory parameter that are left to show: the call sites the
    /// overload check keeps, without test sources when the setting hides them; and whether test
    /// sources were hidden.
    fn wirings(
        &mut self,
        project: &Project,
        path: &str,
        position: Position,
        name: &str,
        param: &str,
        hops: usize,
        receivers: &mut ReceiverCache,
    ) -> Result<(Vec<(bool, Target)>, bool), Error> {
        let src = project.read_file(path)?;
        let tree = self.parse(&src).ok_or(Error::Cancelled)?;
        let mut overloads = factories(tree.root_node(), &src, path)
            .into_iter()
            .filter(|f| f.name == name)
            .collect::<Vec<_>>();
        let (index, slot) = overloads
            .iter()
            .enumerate()
            .find_map(|(i, f)| {
                let slot = f
                    .params
                    .iter()
                    .position(|p| p.name == param && p.position == position)?;
                Some((i, slot))
            })
            .ok_or(Error::Stale)?;
        let fun = overloads.remove(index);
        let root = project.root()?;
        let files = if fun.private {
            BTreeSet::from([path.to_owned()])
        } else {
            candidate_paths(project, name)?
        };
        let mut targets = Vec::new();
        let mut handoffs = Vec::new();
        let mut imported = HashMap::new();
        for candidate in files.iter().filter(|c| sees(c, path, &root)) {
            let source = project.read_file(candidate)?;
            let tree = self.parse(&source).ok_or(Error::Cancelled)?;
            handoffs.extend(collect(
                tree.root_node(),
                &source,
                candidate,
                &fun,
                slot,
                &overloads,
                &mut targets,
                &mut |lookup| {
                    *imported
                        .entry((lookup.clone(), candidate.clone()))
                        .or_insert_with(|| match lookup {
                            Lookup::Callable {
                                path,
                                shape,
                                explicit,
                                scope,
                            } => self.imported_takes(
                                project,
                                &path,
                                candidate,
                                shape.as_ref(),
                                explicit,
                                &scope,
                            ),
                            Lookup::Member(scope) => scope.hides(|ty, parents| {
                                let name = ty.rsplit('.').next().unwrap_or(ty);
                                let paths = receivers
                                    .paths
                                    .entry(name.to_owned())
                                    .or_insert_with(|| candidate_paths(project, name).ok());
                                let Some(paths) = paths else {
                                    return true;
                                };
                                paths.iter().filter(|p| sees(candidate, p, &root)).any(|p| {
                                    let facts =
                                        receivers.files.entry(p.clone()).or_insert_with(|| {
                                            let src = project.read_file(p).ok()?;
                                            let tree = self.parse(&src)?;
                                            Some(kotlin::ReceiverFacts::collect(
                                                tree.root_node(),
                                                &src,
                                            ))
                                        });
                                    facts.as_ref().is_none_or(|f| {
                                        f.hides(&scope, ty, p == candidate, parents)
                                    })
                                })
                            }),
                            Lookup::Value(package, name) => {
                                self.package_value(project, &package, &name, candidate)
                            }
                        })
                },
            ));
        }
        let mut memo = HandoffMemo::default();
        for handoff in handoffs {
            targets.extend(self.follow_handoff(
                project,
                &root,
                &fun,
                slot,
                hops,
                &handoff,
                &BTreeSet::new(),
                &mut memo,
            ));
        }
        let mut targets = targets
            .into_iter()
            .map(|t| (t.via_tests || in_tests(&t.call, &root), t))
            .collect::<Vec<_>>();
        let mut hidden = false;
        if host::setting_bool("showOnlyProductionTargets").unwrap_or(true) {
            hidden = targets.iter().any(|(test, _)| *test);
            targets.retain(|(test, _)| !test);
        }
        targets.retain(|(_, t)| t.rivals.as_ref().is_none_or(|r| r.fits(project, &t.call)));
        dedup(&mut targets);
        Ok((targets, hidden))
    }

    /// The targets downstream of a handoff, translated back to this particular caller.
    fn follow_handoff(
        &mut self,
        project: &Project,
        root: &str,
        fun: &kotlin::Factory,
        slot: usize,
        hops: usize,
        handoff: &Handoff,
        visited: &BTreeSet<Receiving>,
        memo: &mut HandoffMemo,
    ) -> Vec<Target> {
        if handoff.hops >= hops {
            return vec![];
        }
        let Some(place) = memo
            .declarations
            .entry((handoff.callee.clone(), handoff.path.clone()))
            .or_insert_with(|| self.declaration(project, &handoff.callee, &handoff.path))
            .clone()
        else {
            return vec![];
        };
        let receiving = (place.clone(), handoff.arg.clone());
        if visited.contains(&receiving) {
            return vec![];
        }
        let key = (receiving.clone(), visited.clone());
        let mut targets = if let Some(found) = memo.targets.get(&key) {
            found.clone()
        } else {
            let Ok(source) = project.read_file(&place.0) else {
                return vec![];
            };
            let Some(tree) = self.parse(&source) else {
                return vec![];
            };
            let mut found = Vec::new();
            if let Some((_, next)) = handed_over(
                tree.root_node(),
                &source,
                &place.0,
                Position::new(place.1, place.2),
                &handoff.arg,
                fun,
                slot,
                handoff.hops + 1,
                &mut found,
            ) {
                let mut visited = visited.clone();
                visited.insert(receiving);
                for next in next {
                    found.extend(
                        self.follow_handoff(project, root, fun, slot, hops, &next, &visited, memo),
                    );
                }
            }
            let mut seen = BTreeSet::new();
            found.retain(|t| {
                seen.insert((
                    t.path.clone(),
                    t.pos.line,
                    t.pos.character,
                    t.hops,
                    t.via_tests,
                ))
            });
            memo.targets.insert(key, found.clone());
            found
        };
        for target in &mut targets {
            target.via_tests |= in_tests(&handoff.path, root);
            let Some(outer) = target.pass.as_ref().filter(|_| target.path == place.0) else {
                continue;
            };
            let supplied = (|| {
                let src = project.read_file(&place.0).ok()?;
                let tree = self.parse(&src)?;
                let callee = factories(tree.root_node(), &src, &place.0)
                    .into_iter()
                    .find(|f| f.at == Position::new(place.1, place.2))?;
                let caller = project.read_file(&handoff.path).ok()?;
                let tree = self.parse(&caller)?;
                argument_for(
                    tree.root_node(),
                    &caller,
                    &handoff.path,
                    handoff.call,
                    &callee,
                    outer,
                    fun.params[slot].receiver,
                )
            })();
            match supplied {
                Some(Some(next)) => {
                    *target = Target {
                        hops: target.hops,
                        via_tests: target.via_tests,
                        ..next
                    }
                }
                Some(None) => target.pass = None,
                None => (),
            }
        }
        targets
    }

    /// The arguments a target stands for: when it only passes a parameter of its own factory
    /// along, the arguments wired to that parameter, followed within the remaining hops and
    /// without coming back to a parameter already passed.
    fn expand(
        &mut self,
        project: &Project,
        (test, target): (bool, Target),
        hops: usize,
        visited: &BTreeSet<Parameter>,
        memo: &mut Memo,
    ) -> Vec<(bool, Target)> {
        let Some(outer) = target
            .pass
            .clone()
            .filter(|_| target.hops < hops)
            .map(|outer| (target.path.clone(), outer))
            .filter(|key| !visited.contains(key))
        else {
            return vec![(test, target)];
        };
        let key = (outer.clone(), target.hops, visited.clone());
        let expanded = match memo.expansions.get(&key) {
            Some(expanded) => expanded.clone(),
            None => {
                let budget = hops - target.hops - 1;
                let wired = match memo.wirings.get(&(outer.clone(), budget)) {
                    Some(wired) => wired.clone(),
                    None => {
                        let wired = self
                            .wirings(
                                project,
                                &outer.0,
                                Position::new(outer.1.line, outer.1.character),
                                &outer.1.function,
                                &outer.1.parameter,
                                budget,
                                &mut memo.receivers,
                            )
                            .map(|(wired, _)| wired)
                            .unwrap_or_default();
                        memo.wirings.insert((outer.clone(), budget), wired.clone());
                        wired
                    }
                };
                let expanded = (!wired.is_empty()).then(|| {
                    let mut visited = visited.clone();
                    visited.insert(outer);
                    let mut expanded = wired
                        .into_iter()
                        .flat_map(|(test, mut outer)| {
                            outer.hops += target.hops + 1;
                            self.expand(project, (test, outer), hops, &visited, memo)
                        })
                        .collect::<Vec<_>>();
                    dedup(&mut expanded);
                    expanded
                });
                memo.expansions.insert(key, expanded.clone());
                expanded
            }
        };
        expanded.unwrap_or_else(|| vec![(test, target)])
    }

    /// The function every target leads to, when they all lead to the same one.
    fn shared_implementation(
        &mut self,
        project: &Project,
        targets: &[(bool, Target)],
        hops: usize,
    ) -> Option<Place> {
        let mut resolved: HashMap<(&Callee, &str, usize), Option<Place>> = HashMap::new();
        let mut shared = None;
        for (_, target) in targets {
            let key = (
                target.dive.as_ref()?,
                target.path.as_str(),
                hops.saturating_sub(target.hops),
            );
            let place = match resolved.get(&key) {
                Some(place) => place.clone(),
                None => {
                    let place = self.implementation(project, key.0, key.1, key.2);
                    resolved.insert(key, place.clone());
                    place
                }
            }?;
            if *shared.get_or_insert_with(|| place.clone()) != place {
                return None;
            }
        }
        shared
    }
}

/// Sorts targets, production ones first, and keeps one per location.
fn dedup(targets: &mut Vec<(bool, Target)>) {
    sort(targets);
    let mut seen = BTreeSet::new();
    targets.retain(|(_, t)| seen.insert((t.path.clone(), t.pos.line, t.pos.character)));
}

fn sort(targets: &mut [(bool, Target)]) {
    targets.sort_by(|(a_test, a), (b_test, b)| {
        (a_test, &a.path, a.pos.line, a.pos.character, a.hops).cmp(&(
            b_test,
            &b.path,
            b.pos.line,
            b.pos.character,
            b.hops,
        ))
    });
}

fn candidate_paths(project: &Project, name: &str) -> Result<BTreeSet<String>, Error> {
    let search = project.search_text(
        &TextQuery {
            pattern: name.trim_matches('`').to_owned(),
            regex: false,
            case_sensitive: true,
            whole_word: name.chars().all(|ch| ch.is_alphanumeric() || ch == '_'),
            include: vec!["**/*.kt".into()],
            exclude: vec![],
        },
        10_000,
    )?;
    if search.limit_hit {
        return Err(Error::Failed(format!(
            "Too many matches for {name} to list all wired arguments"
        )));
    }
    Ok(search
        .matches
        .into_iter()
        .map(|m| m.location.path)
        .collect())
}

/// Whether code in one file may refer to a declaration in another: production code cannot see test
/// sources.
fn sees(from: &str, to: &str, root: &str) -> bool {
    !in_tests(to, root) || in_tests(from, root)
}

fn in_tests(path: &str, root: &str) -> bool {
    let path = std::path::Path::new(path);
    let mut parts = path
        .strip_prefix(root)
        .unwrap_or(path)
        .iter()
        .map(|p| p.to_string_lossy());
    while let Some(part) = parts.next() {
        if part == "src"
            && let Some(set) = parts.clone().next()
            && (set.starts_with("test") || set.ends_with("Test"))
        {
            return true;
        }
    }
    false
}

impl Target {
    fn pick_item(&self, index: usize, test: bool) -> PickItem {
        let file = std::path::Path::new(&self.path)
            .file_name()
            .map(|f| f.to_string_lossy())
            .unwrap_or_default();
        PickItem::new(&index.to_string(), &self.label).description(&format!(
            "{} · {}:{}{}",
            self.container,
            file,
            self.pos.line + 1,
            if test { " · test" } else { "" }
        ))
    }
}

const KOTLIN_SERVER: &str = "kotlin-lsp";

impl Rivals {
    /// Whether the argument types leave the chosen overload possible after checking qualified
    /// names and exact matches against its rivals.
    fn fits(&self, project: &Project, path: &str) -> bool {
        let mut chosen = true;
        let mut others = vec![true; self.others.len()];
        for (i, (from, to)) in self.args.iter().enumerate() {
            if self
                .others
                .iter()
                .all(|o| same_type(&o[i], &self.chosen[i]))
            {
                continue;
            }
            let Some(actual) = argument_type(project, path, *from, *to) else {
                return true;
            };
            chosen &= same_type(&actual, &self.chosen[i]);
            for (fits, other) in others.iter_mut().zip(&self.others) {
                *fits &= same_type(&actual, &other[i]);
            }
        }
        chosen || !others.contains(&true)
    }
}

fn argument_type(project: &Project, path: &str, from: Position, to: Position) -> Option<String> {
    let pos = |p: Position| serde_json::json!({"line": p.line, "character": p.character});
    let params = serde_json::json!({
        "textDocument": {"uri": file_uri(path)},
        "position": pos(from),
        "range": {"start": pos(from), "end": pos(to)},
    });
    let result = project.language_server_request(
        KOTLIN_SERVER,
        "intellij/expressionType",
        Some(&params.to_string()),
    );
    let result = result.ok()?;
    let types: Vec<serde_json::Value> = serde_json::from_str(&result).ok()?;
    types
        .iter()
        .find(|t| t["range"]["start"] == pos(from) && t["range"]["end"] == pos(to))?["hint"]
        .as_str()
        .map(plain_hint)
}

fn file_uri(path: &str) -> String {
    let mut uri = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// Compares two Kotlin types as written, ignoring whitespace and the parameter names of function
/// types; a package qualifier counts only where both types give one.
fn same_type(a: &str, b: &str) -> bool {
    let (a, b) = (normalize(a), normalize(b));
    a.len() == b.len()
        && a.iter().zip(&b).all(|(a, b)| match (a, b) {
            (Token::Name(a_package, a), Token::Name(b_package, b)) => {
                a == b && (a_package.is_empty() || b_package.is_empty() || a_package == b_package)
            }
            _ => a == b,
        })
}

#[derive(PartialEq)]
enum Token {
    Name(String, String),
    Symbol(char),
}

/// The text of a language-server type hint: its HTML markup removed and entities decoded.
fn plain_hint(hint: &str) -> String {
    let mut plain = String::new();
    let mut in_tag = false;
    for ch in hint.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => plain.push(ch),
            _ => {}
        }
    }
    plain
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// The names of a type, each split into its package and the rest, and the symbols between them;
/// parameter names of function types are left out.
fn normalize(ty: &str) -> Vec<Token> {
    let chars: Vec<char> = ty.chars().filter(|c| !c.is_whitespace()).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_alphabetic() || chars[i] == '_' {
            let mut words = Vec::new();
            loop {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                words.push(chars[start..i].iter().collect::<String>());
                if chars.get(i) == Some(&'.')
                    && chars
                        .get(i + 1)
                        .is_some_and(|c| c.is_alphabetic() || *c == '_')
                {
                    i += 1;
                } else {
                    break;
                }
            }
            if chars.get(i) == Some(&':') {
                i += 1;
                continue;
            }
            let split = words
                .iter()
                .position(|w| !w.starts_with(|c: char| c.is_lowercase()))
                .unwrap_or(words.len() - 1);
            out.push(Token::Name(
                words[..split].join("."),
                words[split..].join("."),
            ));
        } else {
            out.push(Token::Symbol(chars[i]));
            i += 1;
        }
    }
    out
}

impl Plugin for Wiring {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        if id != "navigate" {
            return Err(Error::NotFound(id.into()));
        }
        let (path, line, col, name, param): (String, u32, u32, String, String) =
            serde_json::from_str(arg.unwrap_or(""))
                .map_err(|_| Error::Invalid("Expected a factory parameter".into()))?;
        let project = ctx
            .project()
            .ok_or_else(|| Error::NotFound("Project".into()))?;
        let hops = if host::setting_bool("recursiveDeepDive").unwrap_or(false) {
            MAX_HOPS
        } else {
            0
        };
        let mut memo = Memo::default();
        let (targets, hidden) = self.wirings(
            &project,
            &path,
            Position::new(line, col),
            &name,
            &param,
            hops,
            &mut memo.receivers,
        )?;
        let mut targets = targets
            .into_iter()
            .flat_map(|target| self.expand(&project, target, hops, &BTreeSet::new(), &mut memo))
            .collect::<Vec<_>>();
        dedup(&mut targets);
        if let Some((path, line, character)) = self.shared_implementation(&project, &targets, hops)
        {
            host::open_location(&path, line, character)?;
            return Ok(None);
        }
        let title = format!("Wired arguments for {name}.{param}");
        let target = match targets.as_slice() {
            [] => {
                let message = if hidden {
                    "Only test sources wire this argument; turn off \"Show only production targets\" in Settings › Plugins to list them"
                } else {
                    "No matching Kotlin call sites"
                };
                host::notify(NotificationLevel::Info, &title, message);
                return Ok(None);
            }
            [one] => one,
            _ => {
                let items = targets
                    .iter()
                    .enumerate()
                    .map(|(i, (test, t))| t.pick_item(i, *test))
                    .collect::<Vec<_>>();
                // pick_at answers None on every click in OpenIDEA 0.1.59: its popup reports
                // the close before running the chosen item.
                let Some(key) = host::pick(&title, &items)? else {
                    return Ok(None);
                };
                let index = key.parse::<usize>().map_err(|_| Error::Stale)?;
                targets.get(index).ok_or(Error::Stale)?
            }
        };
        let target = &target.1;
        host::open_location(&target.path, target.pos.line, target.pos.character)?;
        Ok(None)
    }
}
register_plugin!(Wiring, language_features);

#[cfg(test)]
mod tests;
