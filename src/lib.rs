use openidea_plugin::language_features::{Document, GutterAction, LanguageFeatures};
use openidea_plugin::{
    Error, Invocation, NotificationLevel, PickItem, Plugin, Position, Project, TextQuery, host,
    register_plugin,
};
use std::collections::BTreeSet;
use tree_sitter::Parser;

mod kotlin;
use kotlin::{Target, collect, factories};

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
        let (fun, slot) = factories(tree.root_node(), &src)
            .into_iter()
            .filter(|f| f.name == name)
            .find_map(|f| {
                let slot = f
                    .params
                    .iter()
                    .position(|p| p.name == param && p.position == Position::new(line, col))?;
                Some((f, slot))
            })
            .ok_or(Error::Stale)?;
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
                &mut targets,
            );
        }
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
