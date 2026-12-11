use openidea_plugin::language_features::{Document, GutterAction, LanguageFeatures};
use openidea_plugin::{
    Error, Invocation, NotificationLevel, PickItem, Plugin, Position, Project, TextQuery, host,
    register_plugin,
};
use std::collections::{BTreeSet, HashMap};
use tree_sitter::Parser;

mod kotlin;
use kotlin::{Callee, Rivals, Target, chained, collect, factories, top_level_declarations};

struct Wiring {
    parser: Parser,
}

impl Default for Wiring {
    fn default() -> Self {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
            .expect("compatible Kotlin grammar");
        Self { parser }
    }
}

impl LanguageFeatures for Wiring {
    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        let Some(tree) = self.parser.parse(&doc.text, None) else {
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

const MAX_HOPS: usize = 5;

impl Wiring {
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
                    let tree = self.parser.parse(&src, None)?;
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

    /// The project top-level function a callee names, when the first lookup tier that finds a
    /// declaration visible from the caller's file finds exactly that one function.
    fn declaration(&mut self, project: &Project, callee: &Callee, from: &str) -> Option<Place> {
        let names = callee
            .tiers
            .iter()
            .flatten()
            .map(|(_, name)| name.as_str())
            .collect::<BTreeSet<_>>();
        let mut found = BTreeSet::new();
        for name in names {
            for path in candidate_paths(project, name).ok()? {
                let src = project.read_file(&path).ok()?;
                let tree = self.parser.parse(&src, None)?;
                for d in top_level_declarations(tree.root_node(), &src) {
                    if d.private && path != from {
                        continue;
                    }
                    found.insert((
                        d.package.to_owned(),
                        d.name.to_owned(),
                        (path.clone(), d.position.line, d.position.character),
                        d.function,
                    ));
                }
            }
        }
        for tier in &callee.tiers {
            let mut matching = found.iter().filter(|(package, name, _, _)| {
                tier.iter().any(|(p, n)| p == package && n == name)
            });
            if let Some((_, _, place, function)) = matching.next() {
                return (*function && matching.next().is_none()).then(|| place.clone());
            }
        }
        None
    }

    /// The function every target leads to, when they all lead to the same one.
    fn shared_implementation(
        &mut self,
        project: &Project,
        targets: &[(bool, Target)],
        hops: usize,
    ) -> Option<Place> {
        let mut resolved: HashMap<(&Callee, &str), Option<Place>> = HashMap::new();
        let mut shared = None;
        for (_, target) in targets {
            let key = (target.dive.as_ref()?, target.path.as_str());
            let place = match resolved.get(&key) {
                Some(place) => place.clone(),
                None => {
                    let place = self.implementation(project, key.0, key.1, hops);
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
    /// Whether the call may belong to the chosen overload. It is ruled out only when the language
    /// server's argument types match a rival exactly and not the chosen one; any failure keeps it.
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

/// Compares two Kotlin types as written, ignoring whitespace, package qualifiers and the parameter
/// names of function types.
fn same_type(a: &str, b: &str) -> bool {
    normalize(a) == normalize(b)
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

fn normalize(ty: &str) -> String {
    let chars: Vec<char> = ty.chars().filter(|c| !c.is_whitespace()).collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_alphabetic() || chars[i] == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            match chars.get(i) {
                Some('.') if word.starts_with(|c: char| c.is_lowercase()) => i += 1,
                Some(':') => i += 1,
                _ => out.push_str(&word),
            }
        } else {
            out.push(chars[i]);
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
        let src = project.read_file(&path)?;
        let tree = self.parser.parse(&src, None).ok_or(Error::Cancelled)?;
        let mut overloads = factories(tree.root_node(), &src, &path)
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
                    .position(|p| p.name == param && p.position == Position::new(line, col))?;
                Some((i, slot))
            })
            .ok_or(Error::Stale)?;
        let fun = overloads.remove(index);
        let paths = if fun.private {
            BTreeSet::from([path.clone()])
        } else {
            candidate_paths(&project, &name)?
        };
        let mut targets = Vec::new();
        for candidate in paths {
            let source = project.read_file(&candidate)?;
            let tree = self.parser.parse(&source, None).ok_or(Error::Cancelled)?;
            collect(
                tree.root_node(),
                &source,
                &candidate,
                &fun,
                slot,
                &overloads,
                &mut targets,
            );
        }
        let root = project.root()?;
        let mut targets = targets
            .into_iter()
            .map(|t| (in_tests(&t.call, &root), t))
            .collect::<Vec<_>>();
        targets.sort_by(|(a_test, a), (b_test, b)| {
            (a_test, &a.path, a.pos.line, a.pos.character).cmp(&(
                b_test,
                &b.path,
                b.pos.line,
                b.pos.character,
            ))
        });
        let mut hidden = false;
        if host::setting_bool("showOnlyProductionTargets").unwrap_or(true) {
            hidden = targets.iter().any(|(test, _)| *test);
            targets.retain(|(test, _)| !test);
        }
        targets.retain(|(_, t)| t.rivals.as_ref().is_none_or(|r| r.fits(&project, &t.call)));
        let mut seen = BTreeSet::new();
        targets.retain(|(_, t)| seen.insert((t.path.clone(), t.pos.line, t.pos.character)));
        let hops = if host::setting_bool("recursiveDeepDive").unwrap_or(false) {
            MAX_HOPS
        } else {
            0
        };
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
