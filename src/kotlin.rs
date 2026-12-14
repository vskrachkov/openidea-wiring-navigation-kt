use openidea_plugin::Position;
use std::collections::BTreeSet;
use tree_sitter::Node;

fn child<'a>(parent: Node<'a>, kind: &str) -> Option<Node<'a>> {
    parent
        .named_children(&mut parent.walk())
        .find(|node| node.kind() == kind)
}

fn unquoted<'a>(node: Node, source: &'a str) -> &'a str {
    text(node, source).trim_matches('`')
}

fn qualified(name: &str) -> String {
    let mut quoted = false;
    name.chars()
        .filter(|c| {
            quoted ^= *c == '`';
            *c != '`' && (quoted || !c.is_whitespace())
        })
        .collect()
}

fn text<'a>(node: Node, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

fn start(node: Node, src: &str) -> Position {
    let point = node.start_position();
    Position::new(
        point.row as u32,
        src[node.start_byte() - point.column..node.start_byte()]
            .encode_utf16()
            .count() as u32,
    )
}

fn end(node: Node, src: &str) -> Position {
    let point = node.end_position();
    Position::new(
        point.row as u32,
        src[node.end_byte() - point.column..node.end_byte()]
            .encode_utf16()
            .count() as u32,
    )
}

fn package<'a>(root: Node, src: &'a str) -> &'a str {
    child(root, "package_header")
        .and_then(|n| child(n, "qualified_identifier"))
        .map(|n| text(n, src))
        .unwrap_or("")
}

pub(super) struct Parameter<'a> {
    pub(super) name: &'a str,
    pub(super) position: Position,
    default: Option<Node<'a>>,
    ty: Option<Node<'a>>,
    pub(super) type_text: &'a str,
    pub(super) receiver: bool,
    pub(super) vararg: bool,
}
pub(super) struct Factory<'a> {
    node: Node<'a>,
    pub(super) name: &'a str,
    pub(super) at: Position,
    path: &'a str,
    src: &'a str,
    package: &'a str,
    pub(super) private: bool,
    pub(super) params: Vec<Parameter<'a>>,
}

pub(super) fn factories<'a>(root: Node<'a>, src: &'a str, path: &'a str) -> Vec<Factory<'a>> {
    let package = package(root, src);
    let mut out = Vec::new();
    for fun in root
        .named_children(&mut root.walk())
        .filter(|n| n.kind() == "function_declaration")
    {
        if fun.children(&mut fun.walk()).any(|n| n.kind() == ".") {
            continue;
        }
        let (Some(name), Some(list)) = (
            fun.child_by_field_name("name"),
            child(fun, "function_value_parameters"),
        ) else {
            continue;
        };
        let mut params = Vec::new();
        for param in list
            .named_children(&mut list.walk())
            .filter(|n| n.kind() == "parameter")
        {
            let Some(id) = child(param, "identifier") else {
                continue;
            };
            let receiver = has_receiver(param);
            let ty = param
                .named_child(param.named_child_count().saturating_sub(1))
                .filter(|n| n.id() != id.id());
            let vararg = param
                .prev_named_sibling()
                .filter(|n| n.kind() == "parameter_modifiers")
                .is_some_and(|n| text(n, src).split_whitespace().any(|s| s == "vararg"));
            let mut next = param.next_sibling();
            while next.is_some_and(|n| n.is_extra()) {
                next = next.and_then(|n| n.next_sibling());
            }
            let default = next.filter(|n| n.kind() == "=").and_then(|mut n| {
                loop {
                    n = n.next_sibling()?;
                    if !n.is_extra() {
                        return Some(n);
                    }
                }
            });
            params.push(Parameter {
                name: unquoted(id, src),
                position: start(id, src),
                type_text: ty.map(|n| text(n, src)).unwrap_or(""),
                ty,
                default,
                receiver,
                vararg,
            });
        }
        out.push(Factory {
            node: fun,
            name: unquoted(name, src),
            at: start(name, src),
            path,
            src,
            package,
            private: is_private(fun, src),
            params,
        });
    }
    out
}

impl Factory<'_> {
    /// Whether the declaration takes this number of explicit type arguments.
    pub(super) fn takes_types(&self, count: Option<usize>) -> bool {
        count.is_none_or(|n| n == type_parameter_count(self.node))
    }

    fn result_type(&self) -> Option<&str> {
        let explicit = self
            .node
            .children(&mut self.node.walk())
            .find(|n| n.kind() == ":");
        if let Some(colon) = explicit {
            return std::iter::successors(colon.next_named_sibling(), |n| n.next_named_sibling())
                .find(|n| !n.is_extra())
                .map(|n| text(n, self.src));
        }
        let body = child(self.node, "function_body")?;
        let value = body
            .named_children(&mut body.walk())
            .find(|n| !n.is_extra())?;
        if value.kind() == "block" {
            return Some("Unit");
        }
        let name = (value.kind() == "identifier").then(|| unquoted(value, self.src))?;
        self.params
            .iter()
            .find(|p| p.name == name && !p.vararg)
            .map(|p| p.type_text)
    }

    /// A parameter type with each name the factory's file imports explicitly replaced by the
    /// imported path.
    pub(super) fn qualified_type(&self, ty: &str) -> String {
        let mut root = self.node;
        while let Some(parent) = root.parent() {
            root = parent;
        }
        let imports = imports(root, self.src);
        let mut out = String::new();
        let mut word = String::new();
        let mut after_dot = false;
        for ch in ty.chars().chain(std::iter::once(' ')) {
            if ch.is_alphanumeric() || ch == '_' {
                word.push(ch);
                continue;
            }
            if !word.is_empty() {
                match imports.iter().find(|i| !i.star && i.alias == word) {
                    Some(import) if !after_dot => out.push_str(&import.path),
                    _ => out.push_str(&word),
                }
                word.clear();
            }
            if !ch.is_whitespace() {
                after_dot = ch == '.';
            }
            out.push(ch);
        }
        out.pop();
        out
    }
}

fn is_private(declaration: Node, src: &str) -> bool {
    child(declaration, "modifiers")
        .and_then(|n| child(n, "visibility_modifier"))
        .is_some_and(|n| text(n, src) == "private")
}

/// The call a reference stands for when it is passed as a value of a function type: as many
/// positional arguments as the type takes, its receiver included.
fn reference_shape(ty: Option<Node>) -> Option<(Shape, Vec<Node>, Node)> {
    let mut ty = ty?;
    while matches!(ty.kind(), "nullable_type" | "parenthesized_type") {
        ty = ty.named_child(0)?;
    }
    if ty.kind() != "function_type" {
        return None;
    }
    let parameters = child(ty, "function_type_parameters")?;
    let mut types = Vec::new();
    if let Some(receiver) = ty
        .named_children(&mut ty.walk())
        .find(|n| !n.is_extra())
        .filter(|n| *n != parameters)
    {
        types.push(receiver);
    }
    for param in parameters
        .named_children(&mut parameters.walk())
        .filter(|n| !n.is_extra())
    {
        types.push(if param.kind() == "parameter" {
            param
                .named_children(&mut param.walk())
                .filter(|n| !n.is_extra())
                .last()?
        } else {
            param
        });
    }
    Some((
        Shape {
            type_arguments: None,
            names: vec![None; types.len()],
            lambda: false,
        },
        types,
        ty.named_children(&mut ty.walk())
            .filter(|n| !n.is_extra())
            .last()?,
    ))
}

fn has_receiver(param: Node) -> bool {
    takes_receiver(param.named_child(param.named_child_count().saturating_sub(1)))
}

/// Whether a type is a function type with a receiver.
fn takes_receiver(mut ty: Option<Node>) -> bool {
    while let Some(n) = ty.filter(|n| matches!(n.kind(), "nullable_type" | "parenthesized_type")) {
        ty = n.named_child(0);
    }
    ty.is_some_and(|n| {
        n.kind() == "function_type"
            && n.named_child(0)
                .is_some_and(|first| first.kind() != "function_type_parameters")
    })
}

#[derive(Clone)]
pub(super) struct Target {
    pub(super) dive: Option<Callee>,
    pub(super) pass: Option<Outer>,
    pub(super) hops: usize,
    pub(super) via_tests: bool,
    pub(super) path: String,
    pub(super) call: String,
    pub(super) pos: Position,
    pub(super) label: String,
    pub(super) container: String,
    pub(super) rivals: Option<Rivals>,
}

/// A call that also fits other overloads by arity and names: for each argument, its range and the
/// parameter type it binds to in the chosen overload and in each rival.
#[derive(Clone)]
pub(super) struct Rivals {
    pub(super) args: Vec<(Position, Position)>,
    pub(super) chosen: Vec<String>,
    pub(super) others: Vec<Vec<String>>,
}

const MAX_LABEL: usize = 48;

fn concise(expression: &str) -> String {
    let line = expression.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(body) = line.strip_prefix('{')
        && let Some((params, _)) = body.split_once("->")
    {
        let params = params.trim();
        return if params.is_empty() {
            "{ … }".into()
        } else {
            format!("{{ {params} -> … }}")
        };
    }
    if line.chars().count() > MAX_LABEL {
        let head: String = line.chars().take(MAX_LABEL - 1).collect();
        format!("{}…", head.trim_end())
    } else {
        line
    }
}

fn container(node: Node, src: &str, path: &str) -> String {
    let mut function = None;
    let mut class = None;
    let mut parent = node.parent();
    while let Some(n) = parent {
        match n.kind() {
            "function_declaration" if function.is_none() => {
                function = n.child_by_field_name("name").map(|n| text(n, src));
            }
            "class_declaration" | "object_declaration" | "companion_object" if class.is_none() => {
                class = Some(
                    n.child_by_field_name("name")
                        .map_or("Companion", |n| text(n, src)),
                );
            }
            _ => {}
        }
        parent = n.parent();
    }
    match (class, function) {
        (Some(c), Some(f)) => format!("{c}.{f}()"),
        (None, Some(f)) => format!("{f}()"),
        (Some(c), None) => c.into(),
        (None, None) => std::path::Path::new(path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

type Arguments<'t> = (Vec<(Option<Node<'t>>, Node<'t>)>, Option<Node<'t>>);

/// The arguments of a call as written, each with its name when it has one, and its trailing lambda.
fn arguments<'t>(call: Node<'t>, src: &str) -> Option<Arguments<'t>> {
    if let Some((_, value)) = generic_call(call, src) {
        return Some((vec![(None, value)], None));
    }
    let mut values = Vec::new();
    if let Some(args) = child(head(call), "value_arguments") {
        for arg in args
            .named_children(&mut args.walk())
            .filter(|n| n.kind() == "value_argument")
        {
            let mut parts = arg
                .named_children(&mut arg.walk())
                .filter(|n| !n.is_extra())
                .collect::<Vec<_>>();
            let value = parts.pop()?;
            values.push(match parts.as_slice() {
                [] => (None, value),
                [name] => (Some(*name), value),
                _ => return None,
            });
        }
    }
    Some((values, child(call, "annotated_lambda")))
}

/// A call with explicit type arguments and a single positional argument, which the grammar reads
/// as `(name < Type) > (argument)`: the called name and the argument.
fn generic_call<'t>(node: Node<'t>, src: &str) -> Option<(Node<'t>, Node<'t>)> {
    fn operands<'t>(node: Node<'t>, operator: &str) -> Option<(Node<'t>, Node<'t>)> {
        let parts = node
            .children(&mut node.walk())
            .filter(|n| !n.is_extra())
            .collect::<Vec<_>>();
        match parts.as_slice() {
            [left, op, right] if node.kind() == "binary_expression" && op.kind() == operator => {
                Some((*left, *right))
            }
            _ => None,
        }
    }
    let (left, argument) = operands(node, ">")?;
    let (callee, ty) = operands(left, "<")?;
    fn type_name(node: Node, src: &str) -> bool {
        match node.kind() {
            "identifier" => {
                !matches!(
                    text(node, src),
                    "true" | "false" | "null" | "this" | "super"
                ) && binding_of(node, src).is_none_or(|(_, id, _)| {
                    id.parent()
                        .is_some_and(|p| p.kind() == "object_declaration")
                })
            }
            "navigation_expression" => {
                let parts = node
                    .children(&mut node.walk())
                    .filter(|n| !n.is_extra())
                    .collect::<Vec<_>>();
                matches!(parts.as_slice(), [prefix, dot, last] if dot.kind() == "." && type_name(*prefix, src) && last.kind() == "identifier" && type_name(*last, src))
            }
            _ => false,
        }
    }
    if argument.kind() != "parenthesized_expression"
        || !matches!(callee.kind(), "identifier" | "navigation_expression")
        || !type_name(ty, src)
    {
        return None;
    }
    let mut cursor = argument.walk();
    let mut values = argument
        .named_children(&mut cursor)
        .filter(|n| !n.is_extra());
    let value = values.next()?;
    values.next().is_none().then_some((callee, value))
}

/// The called expression of a call, unless the call only takes a trailing lambda for an outer one.
fn called<'t>(node: Node<'t>, src: &str) -> Option<Node<'t>> {
    if node.kind() == "call_expression" && !takes_trailing_lambda(node) {
        head(node).named_child(0)
    } else {
        generic_call(node, src).map(|(callee, _)| callee)
    }
}

/// The names a call gives its arguments, in order, and whether it passes a trailing lambda.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Shape {
    pub(super) type_arguments: Option<usize>,
    names: Vec<Option<String>>,
    lambda: bool,
}

/// The explicit type argument count, including a call parsed as a comparison.
fn type_arguments(call: Node) -> Option<usize> {
    if call.kind() == "binary_expression" {
        return Some(1);
    }
    child(head(call), "type_arguments").map(|list| {
        list.named_children(&mut list.walk())
            .filter(|n| n.kind() == "type_projection")
            .count()
    })
}

fn shape(call: Node, src: &str) -> Option<Shape> {
    let (args, lambda) = arguments(call, src)?;
    Some(Shape {
        type_arguments: type_arguments(call),
        names: args
            .into_iter()
            .map(|(name, _)| name.map(|n| unquoted(n, src).to_owned()))
            .collect(),
        lambda: lambda.is_some(),
    })
}

/// A parameter as a call sees it: its name, and whether an argument for it may be left out.
pub(super) struct Slot<'a> {
    name: &'a str,
    optional: bool,
    vararg: bool,
}

pub(super) fn slots<'a>(params: &[Parameter<'a>]) -> Vec<Slot<'a>> {
    params
        .iter()
        .map(|p| Slot {
            name: p.name,
            optional: p.default.is_some(),
            vararg: p.vararg,
        })
        .collect()
}

impl Shape {
    /// Whether a function with these parameters accepts the call by arity and names.
    pub(super) fn fits(&self, slots: &[Slot]) -> bool {
        let vararg = slots.iter().position(|s| s.vararg);
        let mut filled = vec![false; slots.len()];
        let mut fill = |index: usize| match filled.get_mut(index) {
            Some(f) if !*f => {
                *f = true;
                true
            }
            _ => false,
        };
        for (i, name) in self.names.iter().enumerate() {
            let index = match name {
                None => vararg.filter(|v| i >= *v).unwrap_or(i),
                Some(name) => match slots.iter().position(|s| s.name == name) {
                    Some(index) => index,
                    None => return false,
                },
            };
            if Some(index) != vararg && !fill(index) {
                return false;
            }
        }
        if self.lambda {
            let last = slots.len().checked_sub(1);
            if last.is_none() || last == vararg || !fill(last.unwrap_or(0)) {
                return false;
            }
        }
        slots
            .iter()
            .zip(&filled)
            .all(|(s, f)| *f || s.optional || s.vararg)
    }
}

fn bind<'a>(call: Node<'a>, src: &str, fun: &Factory) -> Option<Vec<(usize, Node<'a>)>> {
    if !fun.takes_types(type_arguments(call)) {
        return None;
    }
    let mut values = vec![None; fun.params.len()];
    let mut order = Vec::new();
    let vararg = fun.params.iter().position(|p| p.vararg);
    let (args, lambda) = arguments(call, src)?;
    for (i, (name, value)) in args.into_iter().enumerate() {
        let index = match name {
            None => vararg.filter(|v| i >= *v).unwrap_or(i),
            Some(name) => fun
                .params
                .iter()
                .position(|p| p.name == unquoted(name, src))?,
        };
        if Some(index) == vararg {
            continue;
        }
        if values.get_mut(index)?.replace(value).is_some() {
            return None;
        }
        order.push(index);
    }
    if let Some(lambda) = lambda {
        let last = fun.params.len().checked_sub(1)?;
        if Some(last) == vararg || values[last].replace(lambda).is_some() {
            return None;
        }
        order.push(last);
    }
    if fun
        .params
        .iter()
        .zip(&values)
        .any(|(p, v)| p.default.is_none() && !p.vararg && v.is_none())
    {
        return None;
    }
    Some(order.into_iter().map(|i| (i, values[i].unwrap())).collect())
}

/// Whether a name read inside a function reaches past every scope between them.
fn reaches(ident: Node, function: Node, name: &str, src: &str) -> bool {
    !scopes(ident)
        .take_while(|(scope, _)| scope.id() != function.id())
        .any(|(scope, from)| {
            declares_it(scope, name)
                || declared_before(scope, from)
                    .iter()
                    .any(|(id, _)| unquoted(*id, src) == name)
        })
}

/// Each enclosing scope of a node, with the child of that scope the node is in.
fn scopes(node: Node) -> impl Iterator<Item = (Node, Node)> {
    std::iter::successors(node.parent().map(|scope| (scope, node)), |(scope, _)| {
        scope.parent().map(|parent| (parent, *scope))
    })
}

/// The bindings of a scope visible from one of its children: in blocks and lambdas only those
/// declared before it, and a local function inside itself.
fn declared_before<'t>(scope: Node<'t>, from: Node) -> Vec<(Node<'t>, Binding<'t>)> {
    let ordered = matches!(scope.kind(), "block" | "lambda_literal");
    bindings(scope)
        .into_iter()
        .filter(|(id, binding)| {
            !ordered
                || id.end_byte() <= from.start_byte()
                || matches!(binding, Binding::Function)
                    && from.start_byte() <= id.start_byte()
                    && id.end_byte() <= from.end_byte()
        })
        .collect()
}

fn walk<'t>(function: Node<'t>, mut visit: impl FnMut(Node<'t>)) {
    let Some(body) = child(function, "function_body") else {
        return;
    };
    let mut cursor = body.walk();
    loop {
        visit(cursor.node());
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

fn invocations<'t>(function: Node<'t>, name: &str, src: &str) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    walk(function, |node| {
        if node.kind() == "call_expression"
            && !takes_trailing_lambda(node)
            && let Some(callee) = head(node).named_child(0)
            && let Some(ident) = match callee.kind() {
                "identifier" => Some(callee),
                "navigation_expression"
                    if callee.named_child_count() == 2
                        && callee
                            .named_child(1)
                            .is_some_and(|n| text(n, src) == "invoke") =>
                {
                    callee.named_child(0).filter(|n| n.kind() == "identifier")
                }
                _ => None,
            }
            && unquoted(ident, src) == name
            && reaches(ident, function, name, src)
        {
            out.push(node);
        }
    });
    out
}

/// The argument of a call a value is passed as: by its name, or by its position.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Arg {
    Named(String),
    Positional(usize),
}

/// A function value passed whole as an argument of a call to a top-level function.
pub(super) struct Handoff {
    pub(super) callee: Callee,
    pub(super) arg: Arg,
    pub(super) path: String,
    pub(super) call: (usize, usize),
    pub(super) hops: usize,
}

fn handoffs(function: Node, name: &str, src: &str, path: &str, hops: usize) -> Vec<Handoff> {
    let mut out = Vec::new();
    walk(function, |node| {
        if node.kind() == "identifier"
            && unquoted(node, src) == name
            && let Some(argument) = node.parent().filter(|n| n.kind() == "value_argument")
            && let mut parts = argument
                .named_children(&mut argument.walk())
                .filter(|n| !n.is_extra())
                .collect::<Vec<_>>()
            && parts.pop().is_some_and(|value| value.id() == node.id())
            && let Some(arguments) = argument.parent()
            && let Some(call) = arguments.parent().filter(|n| n.kind() == "call_expression")
            && let Some(callee) = call.named_child(0)
            && let call = call
                .parent()
                .filter(|outer| takes_trailing_lambda(call) && head(*outer) == call)
                .unwrap_or(call)
            && reaches(node, function, name, src)
            && let Some(callee) = match callee.kind() {
                "navigation_expression" => package_qualified(callee, src, shape(call, src)),
                _ => named(callee.kind() == "identifier", callee, src, shape(call, src)),
            }
            && let Some(arg) = match parts.as_slice() {
                [] => arguments
                    .named_children(&mut arguments.walk())
                    .filter(|n| n.kind() == "value_argument")
                    .position(|n| n.id() == argument.id())
                    .map(Arg::Positional),
                [label] => Some(Arg::Named(unquoted(*label, src).into())),
                _ => None,
            }
        {
            out.push(Handoff {
                callee,
                arg,
                path: path.into(),
                call: (call.start_byte(), call.end_byte()),
                hops,
            });
        }
    });
    out
}

/// The arguments at a slot of every invocation of a function value inside a function, and where
/// the function passes the value on.
fn function_value(
    function: Node,
    name: &str,
    src: &str,
    path: &str,
    slot: usize,
    receiver: bool,
    hops: usize,
    out: &mut Vec<Target>,
) -> Vec<Handoff> {
    for call in invocations(function, name, src) {
        if let Some(&value) = positional(call).get(slot) {
            out.push(Target {
                dive: callee_of(value, src, receiver),
                pass: pass_through(value, src),
                hops,
                via_tests: false,
                rivals: None,
                path: path.into(),
                call: path.into(),
                pos: start(value, src),
                label: concise(text(value, src)),
                container: container(value, src, path),
            });
        }
    }
    handoffs(function, name, src, path, hops)
}

/// Follows a handoff to the top-level function declared at a position: the arguments its
/// invocations of the receiving parameter put at a slot, and where it passes the value on.
#[allow(clippy::too_many_arguments)]
pub(super) fn handed_over<'a>(
    root: Node<'a>,
    src: &'a str,
    path: &'a str,
    at: Position,
    arg: &Arg,
    fun: &Factory,
    slot: usize,
    hops: usize,
    out: &mut Vec<Target>,
) -> Option<(Position, Vec<Handoff>)> {
    let function = factories(root, src, path)
        .into_iter()
        .find(|f| f.at == at)?;
    let vararg = function.params.iter().position(|p| p.vararg);
    let param = match arg {
        Arg::Named(name) => function.params.iter().find(|p| p.name == name)?,
        Arg::Positional(i) if vararg.is_none_or(|v| *i < v) => function.params.get(*i)?,
        Arg::Positional(_) => return None,
    };
    if param.vararg {
        return None;
    }
    let handoffs = function_value(
        function.node,
        param.name,
        src,
        path,
        slot,
        fun.params[slot].receiver,
        hops,
        out,
    );
    Some((param.position, handoffs))
}

fn positional(call: Node) -> Vec<Node> {
    let mut values = child(head(call), "value_arguments")
        .map(|args| {
            args.named_children(&mut args.walk())
                .filter(|n| n.kind() == "value_argument")
                .filter_map(|arg| {
                    arg.named_children(&mut arg.walk())
                        .filter(|n| !n.is_extra())
                        .last()
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    values.extend(child(call, "annotated_lambda"));
    values
}

fn head(call: Node) -> Node {
    match call.named_child(0) {
        Some(inner)
            if inner.kind() == "call_expression" && child(call, "annotated_lambda").is_some() =>
        {
            inner
        }
        _ => call,
    }
}

fn takes_trailing_lambda(call: Node) -> bool {
    call.parent()
        .is_some_and(|outer| outer.kind() == "call_expression" && head(outer).id() == call.id())
}

/// What a call supplies for a parameter: its argument there, or else the default, followed while
/// the default only passes along another parameter of the same call.
fn supplied<'c, 'f>(
    bound: &[(usize, Node<'c>)],
    fun: &Factory<'f>,
    slot: usize,
) -> Option<(Result<Node<'c>, Node<'f>>, bool)> {
    let mut index = slot;
    for _ in 0..=fun.params.len() {
        if let Some(&(_, value)) = bound.iter().find(|(i, _)| *i == index) {
            return Some((Ok(value), fun.params[index].receiver));
        }
        let default = fun.params[index].default?;
        let passed = pass_through(default, fun.src).and_then(|outer| {
            fun.params.iter().position(|p| {
                outer.function == fun.name
                    && p.position == Position::new(outer.line, outer.character)
            })
        });
        match passed {
            Some(next) if !fun.params[next].vararg => index = next,
            _ => return Some((Err(default), fun.params[index].receiver)),
        }
    }
    None
}

/// What the call at a position supplies for a parameter of the function it calls: nothing to say
/// when the parameter is not one of that function's, and no target when the call supplies nothing.
pub(super) fn argument_for(
    root: Node,
    src: &str,
    path: &str,
    at: (usize, usize),
    callee: &Factory,
    outer: &Outer,
    receiver: bool,
) -> Option<Option<Target>> {
    let index = callee.params.iter().position(|p| {
        outer.function == callee.name && p.position == Position::new(outer.line, outer.character)
    })?;
    let call = root
        .named_descendant_for_byte_range(at.0, at.1)
        .filter(|node| node.byte_range() == (at.0..at.1) && called(*node, src).is_some());
    let target =
        |value: Node, src: &str, path: &str, container: String, supplied_receiver| Target {
            dive: callee_of(value, src, receiver || supplied_receiver),
            pass: pass_through(value, src),
            hops: 0,
            via_tests: false,
            rivals: None,
            path: path.into(),
            call: path.into(),
            pos: start(value, src),
            label: concise(text(value, src)),
            container,
        };
    Some(
        call.and_then(|call| bind(call, src, callee))
            .and_then(|bound| supplied(&bound, callee, index))
            .map(|(value, supplied_receiver)| match value {
                Ok(value) => target(
                    value,
                    src,
                    path,
                    container(value, src, path),
                    supplied_receiver,
                ),
                Err(value) => target(
                    value,
                    callee.src,
                    callee.path,
                    format!("{}()", callee.name),
                    supplied_receiver,
                ),
            }),
    )
}

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct CallScope {
    owner: Option<String>,
    imports_invoke: bool,
}

/// A project lookup needed to decide whether an unqualified call is visible.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Lookup {
    Callable {
        path: String,
        shape: Option<Shape>,
        explicit: bool,
        scope: CallScope,
    },
    Value(String, String),
    Member(Receivers),
}

pub(super) fn collect(
    root: Node,
    src: &str,
    path: &str,
    fun: &Factory,
    slot: usize,
    overloads: &[Factory],
    out: &mut Vec<Target>,
    lookup: &mut dyn FnMut(Lookup) -> bool,
) -> Vec<Handoff> {
    let mut handed = Vec::new();
    let full = if fun.package.is_empty() {
        fun.name.to_owned()
    } else {
        format!("{}.{}", fun.package, fun.name)
    };
    let mut names = BTreeSet::new();
    let own = package(root, src) == fun.package;
    let mut starred = false;
    let mut elsewhere = Vec::new();
    let imports = imports(root, src);
    for import in &imports {
        if import.star {
            starred |= import.path == fun.package;
        } else if import.path == full {
            names.insert(import.alias.as_str());
        } else if import.alias == fun.name {
            elsewhere.push(import.path.as_str());
        }
    }
    let implicit = own
        || starred
            && !top_level_declarations(root, src)
                .iter()
                .any(|d| d.name == fun.name);
    let mut visible = |ident: Node, shape: Option<Shape>, comparison: bool| {
        let name = unquoted(ident, src);
        let competes = |path: String, explicit, lookup: &mut dyn FnMut(Lookup) -> bool| {
            path != full
                && lookup(Lookup::Callable {
                    path,
                    shape: shape.clone(),
                    explicit,
                    scope: CallScope {
                        owner: scopes(ident)
                            .map(|(n, _)| n)
                            .find(|n| n.kind() == "class_declaration" && n.parent() == Some(root))
                            .and_then(|n| n.child_by_field_name("name"))
                            .map(|n| in_package(package(root, src), unquoted(n, src))),
                        imports_invoke: imports.iter().any(|i| i.star || i.alias == "invoke"),
                    },
                })
        };
        (if names.contains(name) {
            !imports
                .iter()
                .filter(|i| !i.star && i.alias == name)
                .any(|i| competes(i.path.clone(), true, lookup))
                && !std::iter::once(package(root, src))
                    .chain(imports.iter().filter(|i| i.star).map(|i| i.path.as_str()))
                    .any(|pkg| competes(in_package(pkg, name), false, lookup))
        } else {
            implicit
                && name == fun.name
                && !elsewhere
                    .iter()
                    .any(|import| competes((*import).into(), true, lookup))
        }) && !(comparison && lookup(Lookup::Value(package(root, src).into(), name.into())))
            && Receivers::at(ident, root, src, &imports)
                .is_some_and(|scope| scope.types.is_empty() || !lookup(Lookup::Member(scope)))
    };
    for host in factories(root, src, path) {
        for param in &host.params {
            let Some(ident) = param
                .default
                .filter(|d| d.kind() == "callable_reference" && d.named_child_count() == 1)
                .and_then(|d| d.named_child(0))
                .filter(|n| n.kind() == "identifier")
            else {
                continue;
            };
            let reference = reference_shape(param.ty);
            if shadowed(ident, src)
                || !visible(
                    ident,
                    reference.as_ref().map(|(shape, _, _)| shape.clone()),
                    false,
                )
            {
                continue;
            }
            let referenced = match reference {
                Some((shape, types, result)) => {
                    let exact = |factory: &Factory| {
                        factory.params.len() == types.len()
                            && factory.params.iter().zip(&types).all(|(p, ty)| {
                                super::same_type(
                                    &factory.qualified_type(p.type_text),
                                    &host.qualified_type(text(*ty, src)),
                                )
                            })
                    };
                    let rivals = overloads
                        .iter()
                        .filter(|f| shape.fits(&slots(&f.params)))
                        .collect::<Vec<_>>();
                    fun.result_type().is_some_and(|ty| {
                        super::same_type(
                            &fun.qualified_type(ty),
                            &host.qualified_type(text(result, src)),
                        )
                    }) && shape.fits(&slots(&fun.params))
                        && (rivals.is_empty() || exact(fun) && !rivals.iter().any(|f| exact(f)))
                }
                None => overloads.is_empty(),
            };
            if !referenced {
                continue;
            }
            handed.extend(function_value(
                host.node,
                param.name,
                src,
                path,
                slot,
                fun.params[slot].receiver,
                0,
                out,
            ));
        }
    }
    // Walk iteratively so nested expressions do not consume the Wasm stack.
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if let Some(callee) = called(node, src)
            && (callee.kind() == "identifier"
                && !shadowed(callee, src)
                && visible(callee, shape(node, src), node.kind() == "binary_expression")
                || callee.kind() == "navigation_expression"
                    && qualified(text(callee, src)) == full
                    && !std::iter::successors(Some(callee), |n| n.named_child(0))
                        .find(|n| n.kind() == "identifier")
                        .is_some_and(|root| shadowed(root, src)))
            && let Some(bound) = bind(node, src, fun)
            && let Some((target, pos, label, container, dive, pass)) =
                match supplied(&bound, fun, slot) {
                    Some((Ok(value), receiver)) => Some((
                        path.to_owned(),
                        start(value, src),
                        concise(text(value, src)),
                        container(value, src, path),
                        callee_of(value, src, receiver || fun.params[slot].receiver),
                        pass_through(value, src),
                    )),
                    Some((Err(value), receiver)) => Some((
                        fun.path.to_owned(),
                        start(value, fun.src),
                        concise(text(value, fun.src)),
                        format!("{}()", fun.name),
                        callee_of(value, fun.src, receiver || fun.params[slot].receiver),
                        pass_through(value, fun.src),
                    )),
                    None => None,
                }
        {
            let types = |f: &Factory, b: &[(usize, Node)]| {
                b.iter()
                    .map(|(i, _)| f.qualified_type(f.params[*i].type_text))
                    .collect::<Vec<_>>()
            };
            let others = overloads
                .iter()
                .filter_map(|o| {
                    let b = bind(node, src, o)?;
                    (b.iter()
                        .map(|(_, n)| n.id())
                        .eq(bound.iter().map(|(_, n)| n.id())))
                    .then(|| types(o, &b))
                })
                .collect::<Vec<_>>();
            let rivals = (!others.is_empty()).then(|| Rivals {
                args: bound
                    .iter()
                    .map(|(_, n)| (start(*n, src), end(*n, src)))
                    .collect(),
                chosen: types(fun, &bound),
                others,
            });
            out.push(Target {
                dive,
                pass,
                hops: 0,
                via_tests: false,
                rivals,
                path: target,
                call: path.into(),
                pos,
                label,
                container,
            });
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return handed;
            }
        }
    }
}

struct Import {
    path: String,
    alias: String,
    star: bool,
}

fn imports(root: Node, src: &str) -> Vec<Import> {
    root.named_children(&mut root.walk())
        .filter(|n| n.kind() == "import")
        .filter_map(|import| {
            let path = qualified(text(child(import, "qualified_identifier")?, src));
            Some(Import {
                alias: child(import, "identifier")
                    .map(|n| unquoted(n, src).to_owned())
                    .unwrap_or_else(|| path.rsplit('.').next().unwrap_or(&path).to_owned()),
                path,
                star: import.children(&mut import.walk()).any(|n| n.kind() == "*"),
            })
        })
        .collect()
}

/// A top-level function an argument calls or references, named by the packages and names it may
/// be declared under as seen from the argument's file, in the order Kotlin looks them up.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Callee {
    pub(super) tiers: Vec<Vec<(String, String)>>,
    pub(super) explicit_import: bool,
    pub(super) qualifier_guard: Option<(String, String)>,
    pub(super) shape: Option<Shape>,
}

const MAX_UNWRAP: usize = 8;

/// The top-level function an argument resolves to when it is a call, a callable reference, a
/// lambda whose body is a single call, or a `val` in the same file initialized with one of those.
fn callee_of(value: Node, src: &str, mut receiver: bool) -> Option<Callee> {
    if implicit_receiver(value) {
        return None;
    }
    let mut node = value;
    for _ in 0..MAX_UNWRAP {
        node = match node.kind() {
            "annotated_lambda" | "parenthesized_expression" => node.named_child(0)?,
            "lambda_literal" if !receiver => {
                let body = node
                    .named_children(&mut node.walk())
                    .filter(|n| !n.is_extra() && n.kind() != "lambda_parameters")
                    .collect::<Vec<_>>();
                match body.as_slice() {
                    [only] if only.kind() == "call_expression" => *only,
                    _ => return None,
                }
            }
            "call_expression" => {
                let callee = head(node).named_child(0)?;
                return named(callee.kind() == "identifier", callee, src, shape(node, src));
            }
            "callable_reference" => {
                let reference = node.named_child(0)?;
                return named(node.named_child_count() == 1, reference, src, None);
            }
            "identifier" => {
                receiver |= binding_of(node, src).is_some_and(|(_, _, binding)| {
                    matches!(binding, Binding::Value(Some(property)) if takes_receiver(
                        child(property, "variable_declaration")
                            .and_then(|v| v.named_child(v.named_child_count().saturating_sub(1)))
                            .filter(|n| n.kind() != "identifier"),
                    ))
                });
                val_initializer(node, src)?
            }
            _ => return None,
        };
    }
    None
}

fn implicit_receiver(node: Node) -> bool {
    std::iter::successors(node.parent(), |n| n.parent()).any(|n| match n.kind() {
        "function_declaration" => extension_receiver(n).is_some(),
        "lambda_literal" => lambda_receiver(n).is_some(),
        "class_declaration" | "object_declaration" | "companion_object" | "object_literal" => {
            child(n, "delegation_specifiers").is_some()
        }
        _ => false,
    })
}

/// Whether a scope is a lambda without a parameter list, which may bind `it`.
fn declares_it(scope: Node, name: &str) -> bool {
    name == "it" && scope.kind() == "lambda_literal" && child(scope, "lambda_parameters").is_none()
}

fn shadowed(ident: Node, src: &str) -> bool {
    let name = unquoted(ident, src);
    scopes(ident).any(|(scope, from)| {
        let top = scope.kind() == "source_file";
        declares_it(scope, name)
            || declared_before(scope, from).iter().any(|(id, binding)| {
                unquoted(*id, src) == name && !(top && matches!(binding, Binding::Function))
            })
    })
}

fn named(plain: bool, ident: Node, src: &str, shape: Option<Shape>) -> Option<Callee> {
    if !plain || ident.kind() != "identifier" {
        return None;
    }
    let name = unquoted(ident, src);
    if shadowed(ident, src) {
        return None;
    }
    let mut root = ident;
    while let Some(parent) = root.parent() {
        root = parent;
    }
    let imports = imports(root, src);
    let explicit = imports
        .iter()
        .filter(|i| !i.star && i.alias == name)
        .map(|i| {
            let (package, name) = i.path.rsplit_once('.').unwrap_or(("", &i.path));
            (package.to_owned(), name.to_owned())
        })
        .collect::<Vec<_>>();
    let explicit_import = !explicit.is_empty();
    let mut tiers = vec![
        vec![(package(root, src).to_owned(), name.to_owned())],
        imports
            .iter()
            .filter(|i| i.star)
            .map(|i| (i.path.to_owned(), name.to_owned()))
            .collect(),
    ];
    if explicit_import {
        tiers.insert(0, explicit);
    }
    Some(Callee {
        tiers,
        explicit_import,
        shape,
        qualifier_guard: None,
    })
}

/// A function named by its package, as in `a.b.name`, unless the first name is a value in scope.
fn package_qualified(callee: Node, src: &str, shape: Option<Shape>) -> Option<Callee> {
    fn path<'t>(node: Node<'t>, src: &str) -> Option<(String, Node<'t>)> {
        match node.kind() {
            "identifier" => Some((unquoted(node, src).to_owned(), node)),
            "navigation_expression" if node.named_child_count() == 2 => {
                let (outer, first) = path(node.named_child(0)?, src)?;
                let last = node.named_child(1).filter(|n| n.kind() == "identifier")?;
                Some((format!("{outer}.{}", unquoted(last, src)), first))
            }
            _ => None,
        }
    }
    let (full, first) = path(callee, src)?;
    let root = scopes(first).last()?.0;
    let first_name = unquoted(first, src);
    if shadowed(first, src)
        || imports(root, src)
            .iter()
            .any(|i| i.star || i.alias == first_name)
    {
        return None;
    }
    let guard = (package(root, src).to_owned(), first_name.to_owned());
    let (package, name) = full.rsplit_once('.')?;
    Some(Callee {
        tiers: vec![vec![(package.to_owned(), name.to_owned())]],
        explicit_import: false,
        qualifier_guard: Some(guard),
        shape,
    })
}

/// The function the top-level function declared at a position hands over to: what its single
/// expression body, or the single `return` of its block body, resolves to.
pub(super) fn chained(root: Node, src: &str, position: Position) -> Option<Callee> {
    fn only(node: Node) -> Option<Node> {
        let mut parts = node
            .named_children(&mut node.walk())
            .filter(|n| !n.is_extra())
            .collect::<Vec<_>>();
        parts.pop().filter(|_| parts.is_empty())
    }
    let function = root.named_children(&mut root.walk()).find(|n| {
        n.kind() == "function_declaration"
            && n.child_by_field_name("name")
                .is_some_and(|id| start(id, src) == position)
    })?;
    let returns = function
        .named_children(&mut function.walk())
        .skip_while(|n| n.kind() != "function_value_parameters")
        .skip(1)
        .find(|n| !n.is_extra())
        .filter(|n| n.kind() != "function_body");
    let body = only(child(function, "function_body")?)?;
    let expression = if body.kind() == "block" {
        let statement = only(body).filter(|n| n.kind() == "return_expression")?;
        statement
            .named_children(&mut statement.walk())
            .filter(|n| !n.is_extra())
            .last()?
    } else {
        body
    };
    callee_of(expression, src, takes_receiver(returns))
}

/// The nearest declaration an identifier reads, with the scope declaring it, when it is in the same
/// file; in blocks and lambdas only declarations before the identifier count.
fn binding_of<'t>(ident: Node<'t>, src: &str) -> Option<(Node<'t>, Node<'t>, Binding<'t>)> {
    let name = unquoted(ident, src);
    scopes(ident).find_map(|(scope, from)| {
        if declares_it(scope, name) {
            return Some((scope, scope, Binding::Value(None)));
        }
        declared_before(scope, from)
            .into_iter()
            .filter(|(id, binding)| {
                !matches!(binding, Binding::Function) && unquoted(*id, src) == name
            })
            .last()
            .map(|(id, binding)| (scope, id, binding))
    })
}

/// The initializer of the `val` an identifier reads, when it is declared in an enclosing scope of
/// the same file and nothing in between declares the same name.
fn val_initializer<'t>(ident: Node<'t>, src: &str) -> Option<Node<'t>> {
    let (_, _, Binding::Value(Some(property))) = binding_of(ident, src)? else {
        return None;
    };
    let parts = property.children(&mut property.walk()).collect::<Vec<_>>();
    if overridable(property, src)
        || !parts.iter().any(|n| n.kind() == "val")
        || child(property, "getter")
            .and_then(|g| child(g, "function_body"))
            .is_some()
    {
        return None;
    }
    parts
        .iter()
        .skip_while(|n| n.kind() != "=")
        .skip(1)
        .find(|n| !n.is_extra())
        .copied()
}

/// Whether a member property may be overridden, so that its initializer need not be its value.
fn overridable(property: Node, src: &str) -> bool {
    let Some(class) = property
        .parent()
        .filter(|n| n.kind() == "class_body")
        .and_then(|n| n.parent())
    else {
        return false;
    };
    let modifiers = child(property, "modifiers")
        .map(|m| text(m, src).split_whitespace().collect::<Vec<_>>())
        .unwrap_or_default();
    class
        .children(&mut class.walk())
        .any(|n| n.kind() == "interface")
        || modifiers.iter().any(|m| matches!(*m, "open" | "abstract"))
        || modifiers.contains(&"override") && !modifiers.contains(&"final")
}

/// A parameter of a top-level function, by the position and names of its declaration.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Outer {
    pub(super) line: u32,
    pub(super) character: u32,
    pub(super) function: String,
    pub(super) parameter: String,
}

/// The factory parameter an argument passes along unchanged, directly or through `val`s.
fn pass_through(value: Node, src: &str) -> Option<Outer> {
    let mut node = value;
    for _ in 0..MAX_UNWRAP {
        node = match node.kind() {
            "parenthesized_expression" => node.named_child(0)?,
            "identifier" => match binding_of(node, src)? {
                (_, _, Binding::Value(Some(_))) => val_initializer(node, src)?,
                (scope, id, Binding::Value(None))
                    if scope.kind() == "function_declaration"
                        && scope.parent().is_some_and(|p| p.kind() == "source_file")
                        && !scope.children(&mut scope.walk()).any(|n| n.kind() == ".") =>
                {
                    let position = start(id, src);
                    return Some(Outer {
                        line: position.line,
                        character: position.character,
                        function: unquoted(scope.child_by_field_name("name")?, src).into(),
                        parameter: unquoted(id, src).into(),
                    });
                }
                _ => return None,
            },
            _ => return None,
        };
    }
    None
}

enum Binding<'t> {
    Value(Option<Node<'t>>),
    Function,
}

fn bindings(scope: Node) -> Vec<(Node, Binding)> {
    fn children(n: Node) -> Vec<Node> {
        n.named_children(&mut n.walk()).collect()
    }
    fn variables(n: Node) -> Vec<Node> {
        match n.kind() {
            "variable_declaration" => child(n, "identifier").into_iter().collect(),
            "multi_variable_declaration" => children(n)
                .into_iter()
                .filter_map(|v| child(v, "identifier"))
                .collect(),
            _ => vec![],
        }
    }
    fn parameters<'t>(list: Option<Node<'t>>, kind: &str) -> Vec<(Node<'t>, Binding<'t>)> {
        list.map(children)
            .unwrap_or_default()
            .into_iter()
            .filter(|n| n.kind() == kind)
            .filter_map(|n| child(n, "identifier"))
            .map(|id| (id, Binding::Value(None)))
            .collect()
    }
    let mut out = match scope.kind() {
        "function_declaration" => {
            parameters(child(scope, "function_value_parameters"), "parameter")
        }
        "class_declaration" => parameters(
            child(scope, "primary_constructor").and_then(|c| child(c, "class_parameters")),
            "class_parameter",
        ),
        "lambda_literal" => child(scope, "lambda_parameters")
            .map(children)
            .unwrap_or_default()
            .into_iter()
            .flat_map(variables)
            .map(|id| (id, Binding::Value(None)))
            .collect(),
        "for_statement" => children(scope)
            .into_iter()
            .flat_map(variables)
            .map(|id| (id, Binding::Value(None)))
            .collect(),
        "catch_block" => child(scope, "identifier")
            .map(|id| (id, Binding::Value(None)))
            .into_iter()
            .collect(),
        "when_expression" => child(scope, "when_subject")
            .map(children)
            .unwrap_or_default()
            .into_iter()
            .flat_map(variables)
            .map(|id| (id, Binding::Value(None)))
            .collect(),
        _ => vec![],
    };
    if matches!(
        scope.kind(),
        "block" | "lambda_literal" | "class_body" | "enum_class_body" | "source_file"
    ) {
        let members = children(scope).into_iter().flat_map(|m| match m.kind() {
            "companion_object" => child(m, "class_body").map(children).unwrap_or_default(),
            _ => vec![m],
        });
        for member in members {
            match member.kind() {
                "property_declaration" => match child(member, "variable_declaration") {
                    Some(v) => out.extend(
                        child(v, "identifier").map(|id| (id, Binding::Value(Some(member)))),
                    ),
                    None => out.extend(
                        child(member, "multi_variable_declaration")
                            .map(variables)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|id| (id, Binding::Value(None))),
                    ),
                },
                "object_declaration" => out.extend(
                    member
                        .child_by_field_name("name")
                        .map(|id| (id, Binding::Value(None))),
                ),
                "function_declaration" | "class_declaration" => out.extend(
                    member
                        .child_by_field_name("name")
                        .map(|id| (id, Binding::Function)),
                ),
                _ => {}
            }
        }
    }
    out
}

/// Joins a declaration name to its package or containing class.
fn in_package(package: &str, name: &str) -> String {
    if package.is_empty() {
        name.into()
    } else {
        format!("{package}.{name}")
    }
}

/// Possible qualified names of a spelling in a Kotlin file.
fn visible_names(name: &str, package: &str, imports: &[Import]) -> BTreeSet<String> {
    let (first, rest) = name
        .split_once('.')
        .map_or((name, String::new()), |(first, rest)| {
            (first, format!(".{rest}"))
        });
    let explicit = imports
        .iter()
        .filter(|i| !i.star && i.alias == first)
        .map(|i| format!("{}{rest}", i.path));
    let mut names = BTreeSet::from([in_package(package, name)]);
    names.extend(explicit);
    names.extend(
        imports
            .iter()
            .filter(|i| i.star)
            .map(|i| in_package(&i.path, name)),
    );
    if name.contains('.') {
        names.insert(name.into());
    }
    names
}

/// The classifier named by a receiver or supertype, without its type arguments.
fn classifier(mut ty: Node, src: &str) -> Option<String> {
    while matches!(
        ty.kind(),
        "nullable_type"
            | "parenthesized_type"
            | "delegation_specifier"
            | "constructor_invocation"
            | "explicit_delegation"
    ) {
        ty = ty.named_children(&mut ty.walk()).find(|c| !c.is_extra())?;
    }
    if ty.kind() != "user_type" {
        return None;
    }
    let names = ty
        .named_children(&mut ty.walk())
        .filter(|n| n.kind() == "identifier")
        .map(|n| unquoted(n, src))
        .collect::<Vec<_>>();
    (!names.is_empty()).then(|| names.join("."))
}

/// The declared receiver of an extension function.
fn extension_receiver(function: Node) -> Option<Node> {
    function
        .children(&mut function.walk())
        .find(|n| n.kind() == ".")?
        .prev_named_sibling()
}

/// The receiver type expected for a lambda initializer, default, or expression body.
fn lambda_receiver(lambda: Node) -> Option<Node> {
    let mut expression = lambda;
    while let Some(parent) = expression.parent().filter(|n| {
        matches!(
            n.kind(),
            "parenthesized_expression" | "annotated_lambda" | "function_body"
        )
    }) {
        expression = parent;
    }
    let parent = expression.parent()?;
    let ty = match parent.kind() {
        "property_declaration" => child(parent, "variable_declaration")?.named_child(1)?,
        "function_declaration" => expression.prev_named_sibling()?,
        "function_value_parameters" => expression.prev_named_sibling()?.named_child(1)?,
        _ => return None,
    };
    let mut ty = ty;
    while matches!(ty.kind(), "nullable_type" | "parenthesized_type") {
        ty = ty.named_child(0)?;
    }
    takes_receiver(Some(ty)).then(|| ty.named_child(0))?
}

/// The implicit receiver types at a call and the extension names visible there.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Receivers {
    types: BTreeSet<String>,
    name: String,
    extensions: BTreeSet<String>,
}

impl Receivers {
    fn at(node: Node, root: Node, src: &str, imports: &[Import]) -> Option<Self> {
        let pkg = package(root, src);
        let mut types = BTreeSet::new();
        for (scope, _) in scopes(node) {
            let receiver = match scope.kind() {
                "lambda_literal" => lambda_receiver(scope),
                "function_declaration" => extension_receiver(scope),
                "class_declaration" | "object_declaration" | "object_literal"
                | "companion_object" => {
                    if let Some(name) = scope.child_by_field_name("name") {
                        types.insert(in_package(pkg, unquoted(name, src)));
                    }
                    if let Some(parents) = child(scope, "delegation_specifiers") {
                        for ty in parents
                            .named_children(&mut parents.walk())
                            .filter_map(|n| classifier(n, src))
                        {
                            types.extend(visible_names(&ty, pkg, imports));
                        }
                    }
                    None
                }
                _ => None,
            };
            if let Some(receiver) = receiver {
                let ty = classifier(receiver, src)?;
                if scopes(receiver)
                    .filter_map(|(n, _)| child(n, "type_parameters"))
                    .any(|list| {
                        list.named_children(&mut list.walk())
                            .filter_map(|p| child(p, "identifier"))
                            .any(|id| unquoted(id, src) == ty)
                    })
                {
                    return None;
                }
                types.extend(visible_names(&ty, pkg, imports));
            }
        }
        let name = unquoted(node, src);
        Some(Self {
            types,
            name: name.into(),
            extensions: visible_names(name, pkg, imports),
        })
    }

    /// Checks receiver classes and their ancestors, visiting each qualified type once.
    pub(super) fn hides(&self, mut check: impl FnMut(&str, &mut Vec<String>) -> bool) -> bool {
        let mut pending = self.types.iter().cloned().collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        while let Some(ty) = pending.pop() {
            if seen.insert(ty.clone()) && check(&ty, &mut pending) {
                return true;
            }
        }
        false
    }
}

pub(super) struct ReceiverFacts {
    classes: Vec<ReceiverClass>,
    extensions: Vec<ReceiverExtension>,
}

struct ReceiverClass {
    name: String,
    private: bool,
    members: BTreeSet<String>,
    parents: BTreeSet<String>,
}

struct ReceiverExtension {
    name: String,
    private: bool,
    receivers: BTreeSet<String>,
}

impl ReceiverFacts {
    pub(super) fn collect(root: Node, src: &str) -> Self {
        let pkg = package(root, src);
        let imports = imports(root, src);
        let mut facts = Self {
            classes: Vec::new(),
            extensions: Vec::new(),
        };
        let mut pending = root
            .named_children(&mut root.walk())
            .map(|decl| (decl, pkg.to_owned(), false))
            .collect::<Vec<_>>();
        while let Some((decl, owner, private_owner)) = pending.pop() {
            let Some(id) = decl.child_by_field_name("name") else {
                continue;
            };
            let name = in_package(&owner, unquoted(id, src));
            let private = private_owner || is_private(decl, src);
            match decl.kind() {
                "class_declaration" | "object_declaration" => {
                    let body = child(decl, "class_body");
                    if let Some(body) = body {
                        pending.extend(
                            body.named_children(&mut body.walk())
                                .filter(|n| {
                                    matches!(n.kind(), "class_declaration" | "object_declaration")
                                })
                                .map(|n| (n, name.clone(), private)),
                        );
                    }
                    let mut members = body
                        .into_iter()
                        .flat_map(bindings)
                        .map(|(id, _)| unquoted(id, src).to_owned())
                        .collect::<BTreeSet<_>>();
                    if let Some(params) = child(decl, "primary_constructor")
                        .and_then(|n| child(n, "class_parameters"))
                    {
                        members.extend(
                            params
                                .named_children(&mut params.walk())
                                .filter(|p| {
                                    p.kind() == "class_parameter"
                                        && p.children(&mut p.walk())
                                            .any(|n| matches!(n.kind(), "val" | "var"))
                                })
                                .filter_map(|p| child(p, "identifier"))
                                .map(|id| unquoted(id, src).to_owned()),
                        );
                    }
                    let mut parents = BTreeSet::new();
                    if let Some(supers) = child(decl, "delegation_specifiers") {
                        for parent in supers
                            .named_children(&mut supers.walk())
                            .filter_map(|n| classifier(n, src))
                        {
                            parents.extend(visible_names(&parent, pkg, &imports));
                            parents.insert(in_package(&owner, &parent));
                        }
                    }
                    facts.classes.push(ReceiverClass {
                        name,
                        private,
                        members,
                        parents,
                    });
                }
                "function_declaration" => {
                    if let Some(ty) = extension_receiver(decl).and_then(|n| classifier(n, src)) {
                        facts.extensions.push(ReceiverExtension {
                            name,
                            private,
                            receivers: visible_names(&ty, pkg, &imports),
                        });
                    }
                }
                _ => (),
            }
        }
        facts
    }

    pub(super) fn hides(
        &self,
        scope: &Receivers,
        ty: &str,
        same_file: bool,
        parents: &mut Vec<String>,
    ) -> bool {
        for class in self
            .classes
            .iter()
            .filter(|c| c.name == ty && (same_file || !c.private))
        {
            if class.members.contains(&scope.name) {
                return true;
            }
            parents.extend(class.parents.iter().cloned());
        }
        self.extensions.iter().any(|e| {
            (same_file || !e.private)
                && scope.extensions.contains(&e.name)
                && e.receivers.contains(ty)
        })
    }
}

fn type_parameter_count(declaration: Node) -> usize {
    child(declaration, "type_parameters").map_or(0, |list| {
        list.named_children(&mut list.walk())
            .filter(|n| n.kind() == "type_parameter")
            .count()
    })
}

pub(super) struct Callable<'a> {
    type_parameters: usize,
    slots: Vec<Slot<'a>>,
}

/// The parameter lists a call to the top-level declaration at a position may bind to: a function's
/// own, or a class's constructors; unknown for other declarations, which may still be invoked.
pub(super) fn callables<'a>(
    root: Node<'a>,
    src: &'a str,
    at: Position,
    scope: &CallScope,
) -> Option<Vec<Callable<'a>>> {
    let declaration = root.named_children(&mut root.walk()).find(|n| {
        n.child_by_field_name("name")
            .is_some_and(|id| start(id, src) == at)
    })?;
    let signature = |owner, slots| Callable {
        type_parameters: type_parameter_count(owner),
        slots,
    };
    match declaration.kind() {
        "function_declaration" => factories(root, src, "")
            .into_iter()
            .find(|f| f.at == at)
            .map(|f| vec![signature(declaration, slots(&f.params))]),
        "class_declaration" => {
            let owner = in_package(
                package(root, src),
                unquoted(declaration.child_by_field_name("name")?, src),
            );
            let inside = scope.owner.as_ref() == Some(&owner);
            let body = child(declaration, "class_body");
            let mut lists = Vec::new();
            if let Some(companion) = body.and_then(|b| child(b, "companion_object")) {
                if scope.imports_invoke || child(companion, "delegation_specifiers").is_some() {
                    return None;
                }
                if let Some(body) = child(companion, "class_body") {
                    for method in body.named_children(&mut body.walk()).filter(|n| {
                        n.kind() == "function_declaration" && (inside || !is_private(*n, src))
                    }) {
                        if method
                            .child_by_field_name("name")
                            .is_some_and(|n| unquoted(n, src) == "invoke")
                            && child(method, "modifiers").is_some_and(|m| {
                                text(m, src)
                                    .split_whitespace()
                                    .any(|w| w == "operator" || w == "override")
                            })
                        {
                            lists.push(signature(
                                method,
                                parameter_slots(
                                    child(method, "function_value_parameters"),
                                    "parameter",
                                    src,
                                ),
                            ));
                        }
                    }
                }
            }
            if declaration
                .children(&mut declaration.walk())
                .any(|n| n.kind() == "fun")
            {
                lists.push(signature(
                    declaration,
                    vec![Slot {
                        name: "",
                        optional: false,
                        vararg: false,
                    }],
                ));
            }
            if declaration
                .children(&mut declaration.walk())
                .any(|n| n.kind() == "interface")
                || child(declaration, "modifiers").is_some_and(|m| {
                    text(m, src)
                        .split_whitespace()
                        .any(|w| matches!(w, "abstract" | "sealed" | "enum"))
                })
            {
                return Some(lists);
            }
            let primary = child(declaration, "primary_constructor");
            let secondary = body
                .into_iter()
                .flat_map(|body| {
                    body.named_children(&mut body.walk())
                        .filter(|n| n.kind() == "secondary_constructor")
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            if primary.is_none() && secondary.is_empty() {
                lists.push(signature(declaration, vec![]));
            }
            if let Some(c) = primary.filter(|n| inside || !is_private(*n, src)) {
                lists.push(signature(
                    declaration,
                    parameter_slots(child(c, "class_parameters"), "class_parameter", src),
                ));
            }
            for c in secondary
                .into_iter()
                .filter(|n| inside || !is_private(*n, src))
            {
                lists.push(signature(
                    declaration,
                    parameter_slots(child(c, "function_value_parameters"), "parameter", src),
                ));
            }
            Some(lists)
        }
        _ => None,
    }
}

fn parameter_slots<'a>(list: Option<Node<'a>>, kind: &str, src: &'a str) -> Vec<Slot<'a>> {
    let Some(list) = list else {
        return vec![];
    };
    list.named_children(&mut list.walk())
        .filter(|n| n.kind() == kind)
        .filter_map(|param| {
            let name = unquoted(child(param, "identifier")?, src);
            let mut next = param.next_sibling();
            while next.is_some_and(|n| n.is_extra()) {
                next = next.and_then(|n| n.next_sibling());
            }
            Some(Slot {
                name,
                optional: param.children(&mut param.walk()).any(|n| n.kind() == "=")
                    || next.is_some_and(|n| n.kind() == "="),
                vararg: param
                    .prev_named_sibling()
                    .filter(|n| n.kind() == "parameter_modifiers")
                    .is_some_and(|n| text(n, src).split_whitespace().any(|s| s == "vararg"))
                    || child(param, "parameter_modifiers")
                        .is_some_and(|n| text(n, src).split_whitespace().any(|s| s == "vararg")),
            })
        })
        .collect()
}

/// Whether a call of this shape, or a reference when there is no shape, may bind to a declaration
/// with these parameter lists.
pub(super) fn takes(callables: Option<&[Callable]>, shape: Option<&Shape>) -> bool {
    callables.is_none_or(|lists| {
        lists.iter().any(|c| {
            shape.is_none_or(|s| {
                s.type_arguments.is_none_or(|n| n == c.type_parameters) && s.fits(&c.slots)
            })
        })
    })
}

/// The name positions of the top-level declarations in a file, by package and name, telling
/// functions from the rest; extensions are left out since a call without a receiver cannot reach
/// them.
pub(super) struct Declaration<'a> {
    pub(super) package: &'a str,
    pub(super) name: &'a str,
    pub(super) position: Position,
    pub(super) function: bool,
    pub(super) private: bool,
}

pub(super) fn top_level_declarations<'a>(root: Node, src: &'a str) -> Vec<Declaration<'a>> {
    let package = package(root, src);
    root.named_children(&mut root.walk())
        .filter(|n| !n.children(&mut n.walk()).any(|n| n.kind() == "."))
        .filter_map(|n| {
            let name = match n.kind() {
                "function_declaration" | "class_declaration" | "object_declaration" => {
                    n.child_by_field_name("name")
                }
                "type_alias" => child(n, "identifier"),
                "property_declaration" => {
                    child(n, "variable_declaration").and_then(|v| child(v, "identifier"))
                }
                _ => None,
            }?;
            Some(Declaration {
                package,
                name: unquoted(name, src),
                position: start(name, src),
                function: n.kind() == "function_declaration",
                private: is_private(n, src),
            })
        })
        .collect()
}
