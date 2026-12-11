use openidea_plugin::language_features::{Document, GutterAction, LanguageFeatures};
use openidea_plugin::{
    Error, Invocation, NotificationLevel, PickItem, Plugin, Position, Project, TextQuery, host,
    register_plugin,
};
use std::collections::BTreeSet;
use tree_sitter::Parser;

mod kotlin;
use kotlin::{Rivals, Target, collect, factories};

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
        for fun in factories(tree.root_node(), &doc.text) {
            for p in fun.params {
                let pos = p.position;
                actions.push(GutterAction {
                    line: pos.line,
                    icon: Some("navigate".into()),
                    tooltip: format!("Find wired arguments for {}.{}", fun.name, p.name),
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

impl Target {
    fn pick_item(&self, index: usize, root: &str) -> PickItem {
        let path = std::path::Path::new(&self.path);
        let relative = path.strip_prefix(root).unwrap_or(path);
        PickItem::new(&index.to_string(), &self.label).description(&format!(
            "{}:{}:{}",
            relative.display(),
            self.pos.line + 1,
            self.pos.character + 1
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
        let mut overloads = factories(tree.root_node(), &src)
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
        targets.retain(|t| t.rivals.as_ref().is_none_or(|r| r.fits(&project, &t.path)));
        let title = format!("Wired arguments for {name}.{param}");
        let target = match targets.as_slice() {
            [] => {
                host::notify(
                    NotificationLevel::Info,
                    &title,
                    "No matching Kotlin call sites",
                );
                return Ok(None);
            }
            [one] => one,
            _ => {
                let root = project.root()?;
                let items = targets
                    .iter()
                    .enumerate()
                    .map(|(i, t)| t.pick_item(i, &root))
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
        host::open_location(&target.path, target.pos.line, target.pos.character)?;
        Ok(None)
    }
}
register_plugin!(Wiring, language_features);

#[cfg(test)]
mod tests;
