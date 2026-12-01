//! The Kotlin extractor: one `.kt` file into the index types the Python
//! extractor fills ([`crate::index`], [`crate::calls`]).
//!
//! What differs from Python is in what gets recorded, not in the types: a
//! member's `this` is not a parameter, a constructor is the function
//! `__init__` of its class, a companion's members belong to the enclosing
//! class, and a bare call is [`Callee::Implicit`]. Amendment 7 of the
//! constitution has the rules.

use std::collections::{BTreeSet, HashMap};

use anyhow::{bail, Context, Result};
use tree_sitter::Node;

use crate::calls::{
    Arg, Body, Call, Callee, FnId, FnKind, Function, Param, ParamKind, Scope, TopName, Value,
    ValueKind,
};
use crate::config::{matches_any, Config, EVIDENCE_ONLY};
use crate::index::{is_identifier, join, keep_in, Binding, Class, ClassId, Extracted, FileInfo};

/// Annotations that change how a declaration binds, not who calls it: they
/// exempt nothing.
const BINDING_ONLY: &[&str] = &[
    "JvmStatic",
    "Suppress",
    "Deprecated",
    "Throws",
    "OptIn",
    "Synchronized",
    "VisibleForTesting",
];

/// Parse one Kotlin file and pull out everything the index keeps.
pub(crate) fn extract(relative: &str, source: &str, config: &Config) -> Result<Extracted> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
        .context("failed to set Kotlin language")?;
    let tree = parser.parse(source, None).context("tree-sitter returned no tree")?;
    let root = tree.root_node();
    if root.has_error() {
        bail!("{relative}: syntax error");
    }
    let mut walker = Walker {
        source,
        lines: source.lines().collect(),
        out: Extracted {
            info: FileInfo {
                relative: relative.to_owned(),
                is_test: config.is_test(relative),
                evidence_only: matches_any(relative, EVIDENCE_ONLY),
                scopes: vec![Scope::default()],
                package: Some(String::new()),
                ..FileInfo::default()
            },
            ..Extracted::default()
        },
        interfaces: Vec::new(),
        scope: 0,
        this: None,
        scoped: 0,
        under_main: false,
        outside: false,
        forward: None,
        misread: false,
        detached: None,
    };
    walker.file(root);
    if walker.misread {
        bail!("{relative}: syntax the Kotlin grammar misreads");
    }
    walker.out.info.mentions = mentions(root, source);
    Ok(walker.out)
}

/// A declaration's modifiers: the keywords, and the annotations that are not
/// [`BINDING_ONLY`], dotted.
struct Modifiers<'s> {
    words: Vec<&'s str>,
    annotations: Vec<String>,
}

impl Modifiers<'_> {
    fn has(&self, word: &str) -> bool {
        self.words.contains(&word)
    }

    /// `expect`, `actual` or `external`: the other half is not in this file.
    fn platform(&self) -> bool {
        ["expect", "actual", "external"].iter().any(|word| self.has(word))
    }
}

struct Walker<'s> {
    source: &'s str,
    lines: Vec<&'s str>,
    out: Extracted,
    /// Whether each class in `out.classes` is an `interface`.
    interfaces: Vec<bool>,
    /// The scope being walked, in `out.info.scopes`.
    scope: usize,
    /// The class an explicit `this` or `super` names; `None` at top level
    /// and inside a lambda or an extension function.
    this: Option<ClassId>,
    /// How many lambdas and extension functions enclose the walk.
    scoped: usize,
    under_main: bool,
    /// Declared for callers outside: a `@file:JvmName` file, or inside an
    /// `expect`/`actual`/`external` class.
    outside: bool,
    /// The node id of the call that is a function's whole body, and that function.
    forward: Option<(usize, FnId)>,
    /// A construct the grammar parses without an error but wrongly.
    misread: bool,
    /// Annotations the grammar read as an expression of their own, and the
    /// node id of the declaration below, which they belong to.
    detached: Option<(usize, Vec<Node<'s>>)>,
}

/// The first child of `node` with this kind, named or not.
fn child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    let found = node.children(&mut cursor).find(|child| child.kind() == kind);
    found
}

fn named(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).filter(|child| !child.kind().ends_with("_comment")).collect()
}

/// The expression after `token` (`=`, `by`) among `node`'s children.
fn after<'t>(node: Node<'t>, token: &str) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    let mut children = node.children(&mut cursor).skip_while(|child| child.kind() != token);
    children.nth(1).filter(Node::is_named)
}

fn is_type(kind: &str) -> bool {
    kind.ends_with("_type") || kind == "dynamic"
}

impl<'s> Walker<'s> {
    fn text(&self, node: Node<'s>) -> &'s str {
        self.source[node.byte_range()].trim_matches('`')
    }

    fn file(&mut self, root: Node<'s>) {
        let nodes = named(root);
        for (position, node) in nodes.iter().copied().enumerate() {
            self.reattach(node, nodes.get(position + 1));
            match node.kind() {
                "file_annotation" => {
                    let text = self.text(node);
                    self.outside |= text.contains("JvmName") || text.contains("JvmMultifileClass");
                }
                "package_header" => {
                    let package = child(node, "qualified_identifier").map(|n| self.dotted_text(n));
                    self.out.info.package = package.or(Some(String::new()));
                }
                "import" => self.import(node),
                _ => self.visit(node, "", true),
            }
        }
    }

    /// `a . b` as `a.b`.
    fn dotted_text(&self, node: Node<'s>) -> String {
        let parts: Vec<&str> = named(node).into_iter().map(|part| self.text(part)).collect();
        parts.join(".")
    }

    /// `import a.b.C`, `import a.b.C as D`, `import a.b.*`.
    fn import(&mut self, node: Node<'s>) {
        let Some(path) = child(node, "qualified_identifier") else { return };
        if child(node, "*").is_some() {
            self.out.info.stars.push(self.dotted_text(path));
            return;
        }
        let mut parts: Vec<&str> = named(path).into_iter().map(|part| self.text(part)).collect();
        let Some(name) = parts.pop() else { return };
        let alias = after(node, "as").map(|alias| self.text(alias));
        let binding = Binding::Symbol { module: parts.join("."), name: name.to_owned() };
        self.out
            .info
            .bindings
            .entry(alias.unwrap_or(name).to_owned())
            .and_modify(|slot| {
                if *slot != binding {
                    *slot = Binding::Unknown;
                }
            })
            .or_insert(binding);
    }

    fn modifiers(&self, node: Node<'s>) -> Modifiers<'s> {
        let mut found = Modifiers { words: Vec::new(), annotations: Vec::new() };
        let detached = self.detached.as_ref().filter(|(below, _)| *below == node.id());
        let detached = detached.map(|(_, annotations)| annotations.clone()).unwrap_or_default();
        let own = child(node, "modifiers").map(named).unwrap_or_default();
        for modifier in detached.into_iter().chain(own) {
            if modifier.kind() != "annotation" {
                found.words.push(self.text(modifier));
                continue;
            }
            let invoked = child(modifier, "constructor_invocation").unwrap_or(modifier);
            let name = child(invoked, "user_type").map(|n| self.type_parts(n).join("."));
            let name = name.unwrap_or_default();
            if !BINDING_ONLY.contains(&name.rsplit('.').next().unwrap_or_default()) {
                found.annotations.push(name);
            }
        }
        found
    }

    /// Visit what a declaration's annotations are given: `@Named("x")`.
    fn annotation_arguments(&mut self, node: Node<'s>, prefix: &str) {
        self.visit_all(&child(node, "modifiers").map(named).unwrap_or_default(), prefix);
    }

    /// `a.b.C<T>` as `[a, b, C]`.
    fn type_parts(&self, user_type: Node<'s>) -> Vec<String> {
        let parts = named(user_type).into_iter().filter(|part| part.kind() == "identifier");
        parts.map(|part| self.text(part).to_owned()).collect()
    }

    /// `a.b.c` as `[a, b, c]`; `None` for anything but names joined by dots.
    fn dotted(&self, node: Node<'s>) -> Option<Vec<String>> {
        match node.kind() {
            "identifier" => Some(vec![self.text(node).to_owned()]),
            "navigation_expression" if child(node, "::").is_none() => {
                let [object, name] = named(node)[..] else { return None };
                let mut parts = self.dotted(object)?;
                parts.push(self.text(name).to_owned());
                Some(parts)
            }
            _ => None,
        }
    }

    /// The lines of a definition's header: its first annotation through the
    /// line where `body` opens.
    fn keep(&self, node: Node<'s>, body: Option<Node<'s>>) -> crate::index::Keep {
        let detached = self.detached.as_ref().filter(|(below, _)| *below == node.id());
        let first = detached.and_then(|(_, annotations)| annotations.first()).unwrap_or(&node);
        let start = first.start_position().row;
        let end = body.unwrap_or(node);
        let end = if body.is_some() { end.start_position().row } else { end.end_position().row };
        keep_in(self.lines.get(start..=end).unwrap_or_default(), "// dermestes:")
    }

    fn in_scope(&mut self, scope: Scope, f: impl FnOnce(&mut Self)) {
        let outer = self.scope;
        self.scope = self.out.info.scopes.len();
        self.out.info.scopes.push(scope);
        f(self);
        self.scope = outer;
    }

    /// Bind a local name: it hides whatever the name means further out.
    fn bind(&mut self, name: &str) {
        if self.scope != 0 {
            self.out.info.scopes[self.scope].bindings.insert(name.to_owned(), None);
        }
    }

    fn visit_all(&mut self, nodes: &[Node<'s>], prefix: &str) {
        for (position, node) in nodes.iter().copied().enumerate() {
            self.reattach(node, nodes.get(position + 1));
            self.visit(node, prefix, false);
        }
    }

    /// `@A("x")` on the line above a declaration sometimes comes out of the
    /// grammar as the expression `@A ("x")` followed by a bare declaration.
    /// The annotations still belong to the declaration.
    fn reattach(&mut self, node: Node<'s>, below: Option<&Node<'s>>) {
        let Some(below) = below.filter(|below| below.kind().ends_with("_declaration")) else {
            return;
        };
        let mut annotations = Vec::new();
        let mut expression = Some(node);
        while let Some(annotated) = expression.filter(|n| n.kind() == "annotated_expression") {
            let parts = named(annotated);
            annotations.extend(parts.iter().filter(|part| part.kind() == "annotation"));
            expression = parts.into_iter().find(|part| part.kind() != "annotation");
        }
        if !annotations.is_empty() {
            self.detached = Some((below.id(), annotations));
        }
    }

    /// Visit `node`; `prefix` is the enclosing qualname and `top` whether it
    /// is a top-level declaration.
    fn visit(&mut self, node: Node<'s>, prefix: &str, top: bool) {
        match node.kind() {
            "class_declaration" | "object_declaration" => self.class(node, prefix, top),
            "object_literal" | "enum_entry" => self.anonymous(node, prefix),
            "companion_object" => self.companion(node, prefix),
            "function_declaration" => self.function(node, prefix, top),
            "secondary_constructor" => self.secondary(node, prefix),
            "property_declaration" => self.property(node, prefix, top),
            "type_alias" if top => {
                let name = node.child_by_field_name("type").map(|name| self.text(name));
                self.out.top_names.extend(name.map(|name| (name.to_owned(), TopName::Other)));
            }
            "lambda_literal" | "anonymous_function" => self.lambda(node, prefix),
            "call_expression" => self.call(node, prefix),
            "callable_reference" => {
                let name = named(node).last().map(|name| self.text(*name).to_owned());
                self.out.refs.extend(name);
            }
            "navigation_expression" => {
                let [object, name] = named(node)[..] else {
                    return self.visit_all(&named(node), prefix);
                };
                // `Type::f` and `obj::f` pass `f` as a value; `Foo::class`
                // hands the class to whoever instantiates it.
                if child(node, "::").is_some() {
                    let class = self.dotted(object).and_then(|mut parts| parts.pop());
                    let name = self.text(name);
                    self.out.refs.extend(if name == "class" { class } else { Some(name.into()) });
                }
                self.visit(object, prefix, false);
            }
            "binary_expression" => {
                self.generic_call(node);
                self.visit_all(&named(node), prefix);
            }
            "variable_declaration" => {
                let name = child(node, "identifier").map(|name| self.text(name));
                if let Some(name) = name {
                    self.bind(name);
                }
            }
            "catch_block" => {
                if let Some(name) = child(node, "identifier").map(|name| self.text(name)) {
                    self.bind(name);
                }
                self.visit_all(&child(node, "block").map(named).unwrap_or_default(), prefix);
            }
            "value_argument" => {
                // A string that spells a name, handed to a call or an
                // annotation: a lookup at runtime.
                let spelled = named(node).last().and_then(|value| self.string(*value));
                self.out.strings.extend(spelled.filter(|name| is_identifier(name)));
                self.visit_all(&named(node), prefix);
            }
            "string_literal" | "multiline_string_literal" => {
                let parts = named(node).into_iter().filter(|part| part.kind() == "interpolation");
                self.visit_all(&parts.collect::<Vec<_>>(), prefix);
            }
            "annotation" => {
                let invoked = child(node, "constructor_invocation");
                let arguments = invoked.and_then(|invoked| child(invoked, "value_arguments"));
                self.visit_all(&arguments.map(named).unwrap_or_default(), prefix);
            }
            kind if is_type(kind)
                || matches!(kind, "type_arguments" | "type_parameters" | "type_constraints") => {}
            _ => self.visit_all(&named(node), prefix),
        }
    }

    /// A class, interface or object declaration.
    fn class(&mut self, node: Node<'s>, prefix: &str, top: bool) {
        let Some(name) = node.child_by_field_name("name").map(|name| self.text(name)) else {
            return;
        };
        let modifiers = self.modifiers(node);
        let is_object = node.kind() == "object_declaration";
        let is_interface = child(node, "interface").is_some();
        let body = child(node, "class_body").or_else(|| child(node, "enum_class_body"));
        let outside = self.outside || modifiers.platform();
        let is_abstract = is_interface || modifiers.has("abstract") || modifiers.has("sealed");
        let id = self.declare(node, name, &join(prefix, name), top, body, is_abstract);
        self.annotation_arguments(node, prefix);
        if top {
            self.out.top_names.push((name.to_owned(), TopName::Class(id)));
        } else {
            self.bind(name);
        }
        let qualname = join(prefix, name);
        let primary = child(node, "primary_constructor");
        let was_outside = std::mem::replace(&mut self.outside, outside);
        self.class_body(node, id, body, &qualname, |walker| {
            if is_interface || is_object {
                return;
            }
            // With no primary constructor the secondary ones are all there are.
            let Some(primary) = primary else { return };
            let parameters = child(primary, "class_parameters");
            let mut annotations = walker.modifiers(primary).annotations;
            // A class annotation hands the constructor to a framework.
            annotations.extend(modifiers.annotations.iter().cloned());
            let params = parameters
                .map_or_else(Vec::new, |parameters| walker.class_parameters(parameters, &qualname));
            // `copy` and deserialisers set a data class's parameters.
            let by_convention = walker.outside
                || ["data", "annotation", "value"].iter().any(|word| modifiers.has(word));
            let line = primary.start_position().row + 1;
            let function = walker.constructor(id, &qualname, line, params, annotations);
            walker.out.functions[function].by_convention = by_convention;
        });
        self.outside = was_outside;
        let class = &mut self.out.classes[id];
        let reportable = modifiers.annotations.is_empty()
            && !outside
            && !modifiers.has("sealed")
            && child(node, "fun").is_none();
        class.kind = match (reportable, is_interface, modifiers.has("abstract")) {
            (true, true, _) => Some("interface"),
            (true, false, true) if !class.abstract_methods.is_empty() => Some("abstract class"),
            _ => None,
        };
    }

    /// `object : T { ... }`, or an enum entry: its own body is an anonymous
    /// subclass and its arguments a constructor call.
    fn anonymous(&mut self, node: Node<'s>, prefix: &str) {
        let body = child(node, "class_body");
        if node.kind() == "object_literal" {
            let id = self.declare(node, "<object>", &join(prefix, "<object>"), false, body, false);
            self.class_body(node, id, body, prefix, |_| {});
            return;
        }
        let Some(class) = self.out.info.scopes[self.scope].class else { return };
        let enum_name = self.out.classes[class].name.clone();
        let callee = Callee::Implicit(enum_name.clone());
        self.record(node, callee, child(node, "value_arguments"), None, prefix);
        if body.is_some() {
            let name = child(node, "identifier").map_or("<entry>", |name| self.text(name));
            let id = self.declare(node, name, &join(prefix, name), false, body, false);
            self.out.classes[id].bases = vec![vec![enum_name]];
            self.class_body(node, id, body, prefix, |_| {});
        }
    }

    /// A companion's members are the enclosing class's: `Foo.make()` and a
    /// bare `make()` inside `Foo` both find them there. With supertypes it is
    /// also an implementation of them.
    fn companion(&mut self, node: Node<'s>, prefix: &str) {
        if child(node, "delegation_specifiers").is_some() {
            let name = join(prefix, "Companion");
            let id = self.declare(node, "Companion", &name, false, None, false);
            self.out.classes[id].bases = self.supertypes(node, prefix);
        }
        self.visit_all(&child(node, "class_body").map(named).unwrap_or_default(), prefix);
    }

    /// Add a class with no members yet.
    fn declare(
        &mut self,
        node: Node<'s>,
        name: &str,
        qualname: &str,
        top: bool,
        body: Option<Node<'s>>,
        declared_abstract: bool,
    ) -> ClassId {
        self.interfaces.push(child(node, "interface").is_some());
        self.out.classes.push(Class {
            file: 0,
            name: name.to_owned(),
            qualname: qualname.to_owned(),
            line: node.start_position().row + 1,
            top_level: top,
            bases: Vec::new(),
            metaclass: None,
            methods: BTreeSet::new(),
            abstract_methods: BTreeSet::new(),
            keep: self.keep(node, body),
            declared_abstract: Some(declared_abstract),
            kind: None,
        });
        self.out.classes.len() - 1
    }

    /// Walk a class's supertypes and body in its own scope; `constructor`
    /// runs there first, so the primary constructor's parameters are bound
    /// for both.
    fn class_body(
        &mut self,
        node: Node<'s>,
        id: ClassId,
        body: Option<Node<'s>>,
        qualname: &str,
        constructor: impl FnOnce(&mut Self),
    ) {
        let this = self.this.replace(id);
        let scope = Scope { parent: self.scope, class: Some(id), ..Scope::default() };
        self.in_scope(scope, |walker| {
            constructor(walker);
            if node.kind() != "enum_entry" {
                walker.out.classes[id].bases = walker.supertypes(node, qualname);
            }
            walker.visit_all(&body.map(named).unwrap_or_default(), qualname);
        });
        self.this = this;
    }

    /// Each supertype as dotted parts; `Base(args)` is also a call to
    /// `Base`'s constructor.
    fn supertypes(&mut self, node: Node<'s>, prefix: &str) -> Vec<Vec<String>> {
        let mut bases = Vec::new();
        let specifiers = child(node, "delegation_specifiers").map(named).unwrap_or_default();
        let last = specifiers.len().saturating_sub(1);
        for (position, specifier) in specifiers.into_iter().enumerate() {
            let Some(inner) = named(specifier).into_iter().find(|n| n.kind() != "annotation")
            else {
                continue;
            };
            let user_type =
                if inner.kind() == "user_type" { Some(inner) } else { child(inner, "user_type") };
            let parts = user_type.map(|n| self.type_parts(n)).unwrap_or_default();
            match inner.kind() {
                "constructor_invocation" => {
                    if let Some((name, package)) = parts.split_last() {
                        let callee = if package.is_empty() {
                            Callee::Implicit(name.clone())
                        } else {
                            Callee::Dotted(package.to_vec(), name.clone())
                        };
                        self.record(inner, callee, child(inner, "value_arguments"), None, prefix);
                    }
                }
                "explicit_delegation" => {
                    let delegate = after(inner, "by");
                    // `: I by b { ... }` reads the class body as a lambda
                    // passed to `b`.
                    self.misread |= position == last
                        && child(node, "class_body").is_none()
                        && delegate.is_some_and(|delegate| {
                            delegate.kind() == "call_expression"
                                && child(delegate, "annotated_lambda").is_some()
                        });
                    if let Some(delegate) = delegate {
                        self.visit(delegate, prefix, false);
                    }
                }
                _ => {}
            }
            bases.push(parts);
        }
        bases
    }

    /// A primary constructor's parameters; `val`/`var` ones are properties.
    /// All of them are names in the class's scope.
    fn class_parameters(&mut self, parameters: Node<'s>, prefix: &str) -> Vec<Param> {
        let mut params: Vec<Param> = Vec::new();
        for parameter in named(parameters) {
            let Some(name) = child(parameter, "identifier").map(|name| self.text(name)) else {
                continue;
            };
            self.bind(name);
            self.annotation_arguments(parameter, prefix);
            let default = after(parameter, "=");
            if let Some(default) = default {
                self.visit(default, prefix, false);
            }
            let vararg = self.modifiers(parameter).has("vararg");
            params.push(self.param(name, vararg, &params, default));
        }
        params
    }

    fn param(
        &self,
        name: &str,
        vararg: bool,
        before: &[Param],
        default: Option<Node<'s>>,
    ) -> Param {
        // After a `vararg`, an argument has to be named.
        let kind = if vararg {
            ParamKind::VarArgs
        } else if before.iter().any(|param| param.kind == ParamKind::VarArgs) {
            ParamKind::KeywordOnly
        } else {
            ParamKind::Positional
        };
        Param { name: name.to_owned(), kind, default: default.map(|default| self.value(default)) }
    }

    /// A function's parameters; defaults are visited in the enclosing scope.
    fn parameters(&mut self, node: Node<'s>, prefix: &str) -> Vec<Param> {
        let mut params: Vec<Param> = Vec::new();
        let mut vararg = false;
        let mut cursor = node.walk();
        let children: Vec<Node<'s>> = node.children(&mut cursor).collect();
        for (position, part) in children.iter().enumerate() {
            match part.kind() {
                "parameter_modifiers" => vararg = self.text(*part).contains("vararg"),
                "parameter" => {
                    let Some(name) = child(*part, "identifier").map(|name| self.text(name)) else {
                        continue;
                    };
                    let default = children
                        .get(position + 1)
                        .filter(|next| next.kind() == "=")
                        .and_then(|_| children.get(position + 2))
                        .copied();
                    if let Some(default) = default {
                        self.visit(default, prefix, false);
                    }
                    params.push(self.param(name, vararg, &params, default));
                    vararg = false;
                }
                _ => {}
            }
        }
        params
    }

    /// Add a constructor of class `id`.
    fn constructor(
        &mut self,
        id: ClassId,
        qualname: &str,
        line: usize,
        params: Vec<Param>,
        decorators: Vec<String>,
    ) -> FnId {
        self.out.functions.push(Function {
            file: 0,
            name: "__init__".to_owned(),
            qualname: join(qualname, "constructor"),
            line,
            end_line: line,
            class: Some(id),
            kind: FnKind::StaticMethod,
            params,
            decorators,
            is_abstract: false,
            is_async: false,
            keep: self.out.classes[id].keep,
            body: Body::default(),
            private: false,
            overrides: Some(false),
            open: false,
            by_convention: self.outside,
        });
        self.out.functions.len() - 1
    }

    /// `constructor(...) : this(...) { ... }`. Its delegation is a call to
    /// some constructor we do not pick.
    fn secondary(&mut self, node: Node<'s>, prefix: &str) {
        let Some(class) = self.out.info.scopes[self.scope].class else { return };
        let params = child(node, "function_value_parameters")
            .map_or_else(Vec::new, |parameters| self.parameters(parameters, prefix));
        let scope = Scope {
            parent: self.scope,
            bindings: params.iter().map(|param| (param.name.clone(), None)).collect(),
            ..Scope::default()
        };
        let line = node.start_position().row + 1;
        let annotations = self.modifiers(node).annotations;
        self.constructor(class, prefix, line, params, annotations);
        self.in_scope(scope, |walker| {
            if let Some(delegation) = child(node, "constructor_delegation_call") {
                let callee = Callee::Unknown("__init__".to_owned());
                let arguments = child(delegation, "value_arguments");
                walker.record(delegation, callee, arguments, None, prefix);
            }
            walker.visit_all(&child(node, "block").map(named).unwrap_or_default(), prefix);
        });
    }

    fn function(&mut self, node: Node<'s>, prefix: &str, top: bool) {
        let parts = named(node);
        let modifiers = self.modifiers(node);
        // `fun Type.name()`: the receiver type comes before the name, and
        // the grammar may put the name inside it.
        let receiver = parts
            .iter()
            .take_while(|part| part.kind() != "function_value_parameters")
            .find(|part| is_type(part.kind()))
            .copied();
        let name = node.child_by_field_name("name").map(|name| self.text(name)).unwrap_or_default();
        let name = if name.is_empty() {
            let inside = receiver.map(|receiver| self.type_parts(receiver)).unwrap_or_default();
            inside.last().cloned().unwrap_or_default()
        } else {
            name.to_owned()
        };
        if name.is_empty() {
            return;
        }
        self.annotation_arguments(node, prefix);
        let extension = receiver.is_some();
        let class = self.out.info.scopes[self.scope].class;
        let in_interface = class.is_some_and(|class| self.interfaces[class]);
        let body = child(node, "function_body");
        let params = child(node, "function_value_parameters")
            .map_or_else(Vec::new, |parameters| self.parameters(parameters, prefix));
        let qualname = join(prefix, &name);
        let is_main = top && name == "main";
        let is_abstract = modifiers.has("abstract") || (in_interface && body.is_none());
        let id = self.out.functions.len();
        let (shape, forward) = self.body(node, body, &parts);
        self.out.functions.push(Function {
            file: 0,
            name: name.clone(),
            qualname: qualname.clone(),
            line: child(node, "fun").unwrap_or(node).start_position().row + 1,
            end_line: node.end_position().row + 1,
            class: class.filter(|_| !extension),
            kind: if class.is_some() && !extension {
                FnKind::StaticMethod
            } else {
                FnKind::Function
            },
            params: params.clone(),
            decorators: modifiers.annotations.clone(),
            is_abstract,
            is_async: false,
            keep: self.keep(node, body),
            body: shape,
            private: modifiers.has("private"),
            overrides: Some(modifiers.has("override")),
            open: modifiers.has("open") || is_abstract || in_interface,
            by_convention: modifiers.has("operator")
                || is_main
                || modifiers.platform()
                || self.outside,
        });
        self.forward = forward.map(|call| (call, id));
        match (extension, class) {
            // A call to an extension has a receiver we cannot type: the name
            // is taken, by nothing we can resolve to.
            (true, _) if top => self.out.top_names.push((name, TopName::Other)),
            (true, _) => self.bind(&name),
            (false, _) if top => self.out.top_names.push((name, TopName::Function(id))),
            (false, Some(class)) => {
                let class = &mut self.out.classes[class];
                if is_abstract {
                    class.abstract_methods.insert(name.clone());
                }
                class.methods.insert(name);
            }
            (false, None) => {
                let defs = &mut self.out.info.scopes[self.scope].defs;
                defs.entry(name).and_modify(|slot| *slot = None).or_insert(Some(id));
            }
        }
        let scope = Scope {
            parent: self.scope,
            bindings: params.iter().map(|param| (param.name.clone(), None)).collect(),
            ..Scope::default()
        };
        let this = if extension { self.this.take() } else { self.this };
        self.scoped += usize::from(extension);
        let under_main = self.under_main;
        self.under_main |= is_main;
        self.in_scope(scope, |walker| {
            walker.visit_all(&body.map(named).unwrap_or_default(), &qualname);
        });
        self.under_main = under_main;
        self.scoped -= usize::from(extension);
        self.this = this;
    }

    /// The body's shape, and the id of the node a forwarding call would be.
    fn body(
        &self,
        node: Node<'s>,
        body: Option<Node<'s>>,
        parts: &[Node<'s>],
    ) -> (Body, Option<usize>) {
        let mut nested = false;
        let mut scope = self.scope;
        while scope != 0 && !nested {
            nested = self.out.info.scopes[scope].class.is_none();
            scope = self.out.info.scopes[scope].parent;
        }
        let parameters = child(node, "function_value_parameters");
        let return_type = parts
            .iter()
            .skip_while(|part| part.kind() != "function_value_parameters")
            .find(|part| is_type(part.kind()));
        let mut shape = Body {
            returns_bool: return_type.is_some_and(|annotation| self.text(*annotation) == "Boolean"),
            nested,
            any_param: parameters.map(named).unwrap_or_default().into_iter().any(|parameter| {
                let annotation = named(parameter).into_iter().find(|part| is_type(part.kind()));
                annotation.is_some_and(|annotation| {
                    matches!(self.text(annotation), "Any" | "Any?" | "kotlin.Any" | "kotlin.Any?")
                })
            }),
            ..Body::default()
        };
        // `= expr`, or a block holding one statement.
        let statements = body.map(named).unwrap_or_default();
        let statements = match statements[..] {
            [block] if block.kind() == "block" => named(block),
            _ => statements,
        };
        let [statement] = statements[..] else { return (shape, None) };
        let expr = if statement.kind() == "return_expression" {
            named(statement).into_iter().find(|part| part.kind() != "label")
        } else {
            Some(statement)
        };
        let lines = statement.end_position().row - statement.start_position().row + 1;
        let compound = |kind: &str| {
            kind.ends_with("_statement")
                || kind.ends_with("_declaration")
                || matches!(kind, "if_expression" | "when_expression" | "try_expression")
                || matches!(kind, "lambda_literal" | "anonymous_function" | "object_literal")
        };
        shape.simple = lines <= 2 && !expr.is_some_and(|expr| compound(expr.kind()));
        let call = expr.filter(|expr| expr.kind() == "call_expression");
        (shape, call.map(|call| call.id()))
    }

    /// A property: a name of its scope, and whatever its initializer,
    /// delegate and accessors call.
    fn property(&mut self, node: Node<'s>, prefix: &str, top: bool) {
        let modifiers = self.modifiers(node);
        let mut names = Vec::new();
        for declaration in named(node) {
            match declaration.kind() {
                "variable_declaration" => names.push(declaration),
                "multi_variable_declaration" => names.extend(named(declaration)),
                _ => {}
            }
        }
        let names: Vec<&str> = names
            .into_iter()
            .filter_map(|declaration| child(declaration, "identifier"))
            .map(|name| self.text(name))
            .collect();
        let class = self.out.info.scopes[self.scope].class;
        let has_value =
            ["=", "property_delegate", "getter"].iter().any(|kind| child(node, kind).is_some());
        for name in names {
            if top {
                let upper = name.chars().any(|c| c.is_ascii_uppercase())
                    && !name.chars().any(|c| c.is_ascii_lowercase());
                let constant = child(node, "val").is_some() && (modifiers.has("const") || upper);
                let kind = if constant { TopName::Constant } else { TopName::Other };
                self.out.top_names.push((name.to_owned(), kind));
                continue;
            }
            self.bind(name);
            if let Some(class) = class {
                let is_abstract =
                    modifiers.has("abstract") || (self.interfaces[class] && !has_value);
                let class = &mut self.out.classes[class];
                if is_abstract {
                    class.abstract_methods.insert(name.to_owned());
                    class.methods.insert(name.to_owned());
                }
            }
        }
        for part in named(node) {
            if !matches!(part.kind(), "variable_declaration" | "multi_variable_declaration") {
                self.visit(part, prefix, false);
            }
        }
    }

    /// A lambda or anonymous function: its own scope, where `this` and a
    /// bare call may belong to a receiver we cannot see.
    fn lambda(&mut self, node: Node<'s>, prefix: &str) {
        let mut scope = Scope { parent: self.scope, ..Scope::default() };
        scope.bindings.insert("it".to_owned(), None);
        let this = self.this.take();
        self.scoped += 1;
        self.in_scope(scope, |walker| {
            for part in named(node) {
                if part.kind() == "function_value_parameters" {
                    for param in walker.parameters(part, prefix) {
                        walker.bind(&param.name);
                    }
                } else {
                    walker.visit(part, prefix, false);
                }
            }
        });
        self.scoped -= 1;
        self.this = this;
    }

    /// `name<T>(x)` and `name<T> { }` come out of the grammar as the
    /// comparisons `name < T > (x)`. Keep it as a call we cannot bind.
    fn generic_call(&mut self, node: Node<'s>) {
        let is = |node: Node<'s>, operator: &str| {
            node.child_by_field_name("operator").is_some_and(|found| found.kind() == operator)
        };
        let Some(left) = node.child_by_field_name("left") else { return };
        if !is(node, ">") || left.kind() != "binary_expression" || !is(left, "<") {
            return;
        }
        let callee = left.child_by_field_name("left").and_then(|callee| match callee.kind() {
            "identifier" => Some(self.text(callee)),
            "navigation_expression" => named(callee).last().map(|name| self.text(*name)),
            _ => None,
        });
        if let Some(name) = callee {
            self.push_call(node, Callee::Unknown(name.to_owned()), Vec::new(), true, false);
        }
    }

    /// Record a call, then visit what it contains.
    fn call(&mut self, node: Node<'s>, prefix: &str) {
        let Some(mut function) = node.named_child(0) else { return };
        let lambda = child(node, "annotated_lambda");
        let mut arguments = child(node, "value_arguments");
        // `f(a) { ... }` is a call of `f(a)` with a lambda: one call of `f`.
        if let (Some(_), None, "call_expression") = (lambda, arguments, function.kind()) {
            if child(function, "annotated_lambda").is_none() {
                arguments = child(function, "value_arguments");
                function = function.named_child(0).unwrap_or(function);
            }
        }
        let callee = self.callee(function);
        match function.kind() {
            "identifier" => {}
            "navigation_expression" => {
                if let Some(object) = function.named_child(0) {
                    self.visit(object, prefix, false);
                }
            }
            _ => self.visit(function, prefix, false),
        }
        if let Some(callee) = callee {
            return self.record(node, callee, arguments, lambda, prefix);
        }
        self.visit_all(&arguments.map(named).unwrap_or_default(), prefix);
        self.visit_all(&lambda.map(named).unwrap_or_default(), prefix);
    }

    fn callee(&self, function: Node<'s>) -> Option<Callee> {
        match function.kind() {
            "identifier" => Some(Callee::Implicit(self.text(function).to_owned())),
            "navigation_expression" if child(function, "::").is_none() => {
                let [object, name] = named(function)[..] else { return None };
                let name = self.text(name).to_owned();
                // `this@Outer` and `super<T>` name something else.
                let plain = object.named_child_count() == 0;
                Some(match (object.kind(), self.this) {
                    ("this_expression", Some(class)) if plain => Callee::SelfMethod(class, name),
                    ("super_expression", Some(class)) if plain => Callee::Super(class, name),
                    ("this_expression" | "super_expression", _) => Callee::Unknown(name),
                    _ => match self.dotted(object) {
                        Some(parts) => Callee::Dotted(parts, name),
                        None => Callee::Unknown(name),
                    },
                })
            }
            _ => None,
        }
    }

    /// Read a call's arguments, visit them, and add the call.
    fn record(
        &mut self,
        node: Node<'s>,
        callee: Callee,
        arguments: Option<Node<'s>>,
        lambda: Option<Node<'s>>,
        prefix: &str,
    ) {
        let mut args = Vec::new();
        let mut splat = false;
        for argument in arguments.map(named).unwrap_or_default() {
            let parts = named(argument);
            let Some(value) = parts.last().copied() else { continue };
            if value.kind() == "spread_expression" {
                splat = true;
            } else if child(argument, "=").is_some() && parts.len() == 2 {
                args.push(Arg::Keyword(self.text(parts[0]).to_owned(), self.value(value)));
            } else {
                args.push(Arg::Positional(self.value(value)));
            }
            self.visit(argument, prefix, false);
        }
        if let Some(lambda) = lambda {
            args.push(Arg::Positional(self.value(lambda)));
            self.visit_all(&named(lambda), prefix);
        }
        self.push_call(node, callee, args, splat, lambda.is_some());
    }

    fn push_call(
        &mut self,
        node: Node<'s>,
        callee: Callee,
        args: Vec<Arg>,
        splat: bool,
        trailing: bool,
    ) {
        if let Some((_, function)) = self.forward.filter(|(id, _)| *id == node.id()) {
            self.out.functions[function].body.forward = Some(self.out.calls.len());
        }
        self.out.calls.push(Call {
            file: 0,
            line: node.start_position().row + 1,
            scope: self.scope,
            callee,
            args,
            splat,
            under_main: self.under_main,
            trailing,
            scoped: self.scoped > 0,
        });
    }

    fn value(&self, node: Node<'s>) -> Value {
        let kind = self
            .literal_key(node)
            .map(ValueKind::Literal)
            .or_else(|| self.dotted(node).map(ValueKind::Name))
            .unwrap_or(ValueKind::Other);
        Value {
            text: self.source[node.byte_range()].to_owned(),
            line: node.start_position().row + 1,
            kind,
        }
    }

    fn literal_key(&self, node: Node<'s>) -> Option<String> {
        match node.kind() {
            "number_literal" | "float_literal" | "character_literal" => {
                Some(self.text(node).to_owned())
            }
            "identifier" => {
                let text = self.text(node);
                matches!(text, "true" | "false" | "null").then(|| text.to_owned())
            }
            "string_literal" | "multiline_string_literal" => {
                self.string(node).map(|content| format!("{content:?}"))
            }
            "unary_expression" => {
                let operand = node.child_by_field_name("argument")?;
                let negative = node.child_by_field_name("operator")?.kind() == "-";
                (negative && matches!(operand.kind(), "number_literal" | "float_literal"))
                    .then(|| format!("-{}", self.text(operand)))
            }
            _ => None,
        }
    }

    /// The content of a string literal with no template in it.
    fn string(&self, node: Node<'s>) -> Option<String> {
        if !matches!(node.kind(), "string_literal" | "multiline_string_literal") {
            return None;
        }
        let raw = &self.source[node.byte_range()];
        let content = raw.trim_start_matches('"').trim_end_matches('"');
        (!content.contains('$')).then(|| content.to_owned())
    }
}

/// Every identifier in a file, the names a plain string literal spells
/// (`"f"`, `"pkg.Cls.f"`) and the names a template reads (`"$f"`), with the
/// lines they occur on. Comments are not code.
fn mentions(root: Node<'_>, source: &str) -> HashMap<String, Vec<usize>> {
    let mut found: HashMap<String, Vec<usize>> = HashMap::new();
    let mut add = |name: &str, line: usize| match found.get_mut(name) {
        Some(lines) if lines.last() == Some(&line) => {}
        Some(lines) => lines.push(line),
        None => {
            found.insert(name.to_owned(), vec![line]);
        }
    };
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        let line = node.start_position().row + 1;
        let text = &source[node.byte_range()];
        match node.kind() {
            "identifier" => add(text.trim_matches('`'), line),
            "string_literal" | "multiline_string_literal" => {
                let content = text.trim_start_matches('"').trim_end_matches('"');
                let spelled = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '$');
                let mut row = line;
                for (position, piece) in content.split('$').enumerate() {
                    let names = if position == 0 && content.chars().all(spelled) {
                        piece.split(['.', ':']).collect()
                    } else if position > 0 {
                        let end = piece.find(|c: char| !(c.is_alphanumeric() || c == '_'));
                        vec![&piece[..end.unwrap_or(piece.len())]]
                    } else {
                        Vec::new()
                    };
                    names.into_iter().filter(|name| is_identifier(name)).for_each(|n| add(n, row));
                    row += piece.matches('\n').count();
                }
            }
            _ => {}
        }
        if !node.kind().ends_with("_comment") && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return found;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Keep;

    fn extract_one(source: &str) -> Extracted {
        extract("src/main/kotlin/a/M.kt", source, &Config::default()).expect("parses")
    }

    fn function<'e>(extracted: &'e Extracted, qualname: &str) -> &'e Function {
        let found = extracted.functions.iter().find(|function| function.qualname == qualname);
        found.unwrap_or_else(|| panic!("no function {qualname}"))
    }

    fn call<'e>(extracted: &'e Extracted, callee: &Callee) -> &'e Call {
        let found = extracted.calls.iter().find(|call| call.callee == *callee);
        found.unwrap_or_else(|| panic!("no call {callee:?} in {:?}", extracted.calls))
    }

    fn implicit(name: &str) -> Callee {
        Callee::Implicit(name.to_owned())
    }

    #[test]
    fn package_and_imports_bind_names() {
        let src = "package a.b\n\nimport c.d.E\nimport c.d.F as G\nimport h.i.*\nimport c.x.E\n";
        let info = extract_one(src).info;
        assert_eq!(info.package.as_deref(), Some("a.b"), "package");
        let symbol =
            |module: &str, name: &str| Binding::Symbol { module: module.into(), name: name.into() };
        assert_eq!(info.bindings["G"], symbol("c.d", "F"), "the alias is the local name");
        assert_eq!(info.bindings["E"], Binding::Unknown, "imported from two places");
        assert_eq!(info.stars, vec!["h.i"], "star import");
        assert_eq!(extract_one("fun f() = 1\n").info.package.as_deref(), Some(""), "no package");
    }

    #[test]
    fn primary_constructor_is_init_with_defaults() {
        let src = "class Svc(private val repo: Repo, val n: Int = 3, vararg tags: String) : Base(repo, 1) {\n    fun run() = repo.find(n)\n}\n";
        let extracted = extract_one(src);
        let init = function(&extracted, "Svc.constructor");
        assert_eq!(init.name, "__init__", "resolved like a Python constructor");
        assert_eq!(init.kind, FnKind::StaticMethod, "no receiver among the parameters");
        let params: Vec<(&str, ParamKind, Option<&str>)> = init
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.kind, p.default.as_ref().map(|d| d.text.as_str())))
            .collect();
        assert_eq!(
            params,
            vec![
                ("repo", ParamKind::Positional, None),
                ("n", ParamKind::Positional, Some("3")),
                ("tags", ParamKind::VarArgs, None),
            ],
            "parameters in order"
        );
        assert_eq!(extracted.classes[0].bases, vec![vec!["Base".to_owned()]], "supertype");
        let base = call(&extracted, &implicit("Base"));
        assert_eq!(base.args.len(), 2, "the supertype's constructor is called");
        let find = call(&extracted, &Callee::Dotted(vec!["repo".into()], "find".into()));
        assert!(!find.scoped, "a typed receiver is a possible call by name");
        assert!(extracted.info.scopes[1].bindings.contains_key("repo"), "a class-scope name");
    }

    #[test]
    fn companion_and_object_members_belong_to_their_class() {
        let src = "class Foo {\n    companion object {\n        const val K = 1\n        fun make() = Foo()\n    }\n    fun go() = make()\n}\nobject Reg {\n    fun add(x: Int) = this.put(x)\n    fun put(x: Int) = x\n}\n";
        let extracted = extract_one(src);
        assert_eq!(function(&extracted, "Foo.make").class, Some(0), "companion member of Foo");
        assert!(extracted.classes[0].methods.contains("make"), "found by Foo.make()");
        assert_eq!(function(&extracted, "Reg.add").class, Some(1), "object member");
        call(&extracted, &Callee::SelfMethod(1, "put".into()));
        assert_eq!(extracted.classes[1].declared_abstract, Some(false), "an object is concrete");
        let tops: Vec<&str> = extracted.top_names.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(tops, vec!["Foo", "Reg"], "both resolve by name");
    }

    #[test]
    fn an_extension_function_takes_the_name_and_resolves_to_nothing() {
        let src = "fun String.shout() = uppercase()\nfun <T> List<T>.second(): T = this[1]\nclass A {\n    private fun Int.twice() = this * 2\n    fun f() = this.g()\n    fun g() = 1\n}\n";
        let extracted = extract_one(src);
        for name in ["shout", "second", "A.twice"] {
            let function = function(&extracted, name);
            assert_eq!((function.class, function.kind), (None, FnKind::Function), "{name}");
        }
        assert!(
            matches!(extracted.top_names[..2], [(_, TopName::Other), (_, TopName::Other)]),
            "the name is taken, by nothing a call resolves to"
        );
        assert!(call(&extracted, &implicit("uppercase")).scoped, "the receiver may take the call");
        call(&extracted, &Callee::SelfMethod(0, "g".into()));
    }

    #[test]
    fn an_overloaded_name_is_declared_twice() {
        let src = "fun load(a: Int) = a\nfun load(a: String) = a\nclass C {\n    constructor(a: Int)\n    constructor(a: Int, b: Int) : this(a)\n}\n";
        let extracted = extract_one(src);
        let loads = extracted.top_names.iter().filter(|(name, _)| name == "load").count();
        assert_eq!(loads, 2, "`Index::add` turns a name declared twice into unknown");
        let inits = extracted.functions.iter().filter(|f| f.name == "__init__").count();
        assert_eq!(inits, 2, "two constructors: `C(...)` resolves to neither");
        call(&extracted, &Callee::Unknown("__init__".into()));
    }

    #[test]
    fn named_spread_and_trailing_lambda_arguments() {
        let src = "fun t(xs: Array<Int>) {\n    f(1, name = \"x\") { it }\n    g(*xs)\n    h { 2 }\n    make<Foo>(3)\n}\n";
        let extracted = extract_one(src);
        let f = call(&extracted, &implicit("f"));
        assert!(f.trailing, "the lambda is the last parameter's argument");
        assert!(
            matches!(&f.args[..], [Arg::Positional(one), Arg::Keyword(name, x), Arg::Positional(_)]
                if one.kind == ValueKind::Literal("1".into())
                    && name == "name"
                    && x.kind == ValueKind::Literal("\"x\"".into())),
            "got {:?}",
            f.args
        );
        assert_eq!(extracted.calls.iter().filter(|call| call.callee == implicit("f")).count(), 1);
        assert!(call(&extracted, &implicit("g")).splat, "spread");
        assert!(call(&extracted, &implicit("h")).trailing, "a lambda with no parentheses");
        let generic = call(&extracted, &Callee::Unknown("make".into()));
        assert!(generic.splat, "a generic call parses as comparisons: kept, bound to nothing");
    }

    #[test]
    fn modifiers_become_facts() {
        let src = "interface I {\n    val id: Int\n    fun a()\n    fun b() = 1\n}\nabstract class B : I {\n    abstract fun c()\n    open fun d() = 1\n    override fun a() {}\n    private fun e() = 2\n    operator fun plus(o: B) = o\n    @Scheduled(fixedRate = 5) @Suppress(\"x\") fun tick() {}\n}\nfun main() { run() }\n";
        let extracted = extract_one(src);
        let (a, b) = (function(&extracted, "I.a"), function(&extracted, "I.b"));
        assert!(a.is_abstract && a.open && b.open && !b.is_abstract, "interface members");
        assert_eq!(extracted.classes[0].kind, Some("interface"), "reportable");
        let members: Vec<&str> = extracted.classes[0].methods.iter().map(String::as_str).collect();
        assert_eq!(members, vec!["a", "b", "id"], "members, the abstract property included");
        assert_eq!(extracted.classes[1].kind, Some("abstract class"), "has an abstract member");
        assert_eq!(extracted.classes[1].declared_abstract, Some(true), "declared");
        assert_eq!(function(&extracted, "B.a").overrides, Some(true), "override");
        assert_eq!(function(&extracted, "B.d").overrides, Some(false), "not an override");
        assert!(function(&extracted, "B.d").open && !function(&extracted, "B.e").open, "open");
        assert!(function(&extracted, "B.e").private, "private");
        assert!(function(&extracted, "B.plus").by_convention, "operator");
        assert_eq!(function(&extracted, "B.tick").decorators, vec!["Scheduled"], "not @Suppress");
        assert!(function(&extracted, "main").by_convention, "main");
        assert!(call(&extracted, &implicit("run")).under_main, "a call inside main");
    }

    #[test]
    fn classes_one_impl_must_not_report() {
        let src = "sealed interface S\n@Marker interface M {\n    fun a()\n}\nabstract class NoAbstract {\n    fun a() = 1\n}\nexpect interface P {\n    fun a()\n}\nval x = object : S { }\nenum class E(val n: Int) : S {\n    A(1),\n    B(2) {\n        override fun toString() = \"b\"\n    }\n}\n";
        let extracted = extract_one(src);
        let kinds: Vec<Option<&str>> = extracted.classes.iter().map(|class| class.kind).collect();
        assert!(kinds.iter().all(Option::is_none), "none is a target: {kinds:?}");
        let object = extracted.classes.iter().find(|class| class.name == "<object>").expect("it");
        assert_eq!(object.bases, vec![vec!["S".to_owned()]], "an anonymous implementation");
        assert_eq!(object.declared_abstract, Some(false), "and a concrete one");
        let entries = extracted.calls.iter().filter(|call| call.callee == implicit("E")).count();
        assert_eq!(entries, 2, "each entry calls the enum's constructor");
    }

    #[test]
    fn data_and_annotated_classes_hand_their_constructor_away() {
        let src = "data class D(val a: Int = 1)\n@Singleton class S @Inject constructor(val a: Int)\nclass P(val a: Int)\n";
        let extracted = extract_one(src);
        assert!(function(&extracted, "D.constructor").by_convention, "copy sets it");
        assert_eq!(function(&extracted, "S.constructor").decorators, vec!["Inject", "Singleton"]);
        let plain = function(&extracted, "P.constructor");
        assert!(!plain.by_convention && plain.decorators.is_empty(), "a plain class is a target");
    }

    #[test]
    fn references_and_strings_are_recorded() {
        let src = "fun t() {\n    xs.map(::conv).map(Foo::size).map(o::go)\n    bind(Impl::class)\n    call(\"lookup\", \"two words\", \"$tpl\")\n}\n@Named(\"qualifier\") class Q\n";
        let extracted = extract_one(src);
        let mut refs = extracted.refs.clone();
        refs.sort();
        assert_eq!(refs, vec!["Impl", "conv", "go", "size"], "callable references and a class");
        let mut strings = extracted.strings;
        strings.sort();
        assert_eq!(strings, vec!["lookup", "qualifier"], "strings that are exactly a name");
    }

    #[test]
    fn mentions_cover_templates_and_skip_comments() {
        let src = "// gone()\nfun t(a: Int) = \"$first and ${second(a)} then `x`\" + \"\"\"\n  $third\n\"\"\" + \"pkg.Cls.fourth\" + \"not a name\"\n/* gone() */\nfun `odd name`() = 1\n";
        let mentions = extract_one(src).info.mentions;
        for (name, line) in [("first", 2), ("second", 2), ("third", 3), ("fourth", 4), ("Cls", 4)] {
            assert_eq!(mentions.get(name), Some(&vec![line]), "{name}");
        }
        assert!(mentions.contains_key("odd name"), "backticks are not part of the name");
        assert!(!mentions.contains_key("gone") && !mentions.contains_key("not"), "not code");
    }

    #[test]
    fn keep_reads_a_wrapped_header() {
        let src = "@Suppress(\"x\")  // dermestes: keep seam\nfun a(\n    x: Int,\n) = x\n\nfun b(\n    x: Int,\n): Int {  // dermestes: keep\n    return x\n}\n\nfun c() = 1\n// dermestes: keep not a header\ninterface I {  // dermestes: keep api\n    fun m()\n}\n";
        let extracted = extract_one(src);
        assert_eq!(function(&extracted, "a").keep, Keep::WithReason, "on the annotation's line");
        assert_eq!(
            function(&extracted, "b").keep,
            Keep::MissingReason,
            "on the opening brace line, bare"
        );
        assert_eq!(function(&extracted, "c").keep, Keep::None, "a comment below is not the header");
        assert_eq!(extracted.classes[0].keep, Keep::WithReason, "a class header");
        assert_eq!(function(&extracted, "I.m").keep, Keep::None, "the body is not the header");
    }

    #[test]
    fn a_detached_annotation_still_belongs_to_the_declaration_below() {
        let src = "@Suppress(\"x\")\nfun a(\n    x: Int,\n) = x\n\n@Get(\"/b\") // why\nfun b() = 1\n\n@Component\n@Profile(\"dev\")\nclass C(val x: Int)\n\n@Get(\"/d\")\nfun d(\n    x: Int,\n) = x\n";
        let extracted = extract_one(src);
        assert!(function(&extracted, "a").decorators.is_empty(), "@Suppress exempts nothing");
        assert_eq!(function(&extracted, "b").decorators, vec!["Get"], "attached by the grammar");
        assert_eq!(function(&extracted, "d").decorators, vec!["Get"], "reattached here");
        let mut on_class = function(&extracted, "C.constructor").decorators.clone();
        on_class.sort();
        assert_eq!(on_class, vec!["Component", "Profile"], "class annotations");
        assert_eq!(extracted.classes[0].kind, None, "an annotated class");
    }

    #[test]
    fn body_shapes() {
        let src = "private fun a(x: Int) = g(x)\nfun b(x: Int): Boolean { return g(x) }\nfun c(x: Any?) { g(x) }\nfun d(x: Int) = if (x > 0) g(x) else 0\nfun e(x: Int) { val y = x; g(y) }\nfun f(x: Int) = g(x).h()\nclass K {\n    fun m() {\n        fun local() = 1\n    }\n}\n";
        let extracted = extract_one(src);
        let shape = |name: &str| function(&extracted, name).body;
        let forwards_to_g = |name: &str| {
            shape(name).forward.is_some_and(|call| extracted.calls[call].callee == implicit("g"))
        };
        assert!(forwards_to_g("a") && shape("a").simple, "expression body");
        assert!(forwards_to_g("b") && shape("b").returns_bool, "a block with one return");
        assert!(forwards_to_g("c") && shape("c").any_param, "a block with one call");
        assert!(shape("d").forward.is_none() && !shape("d").simple, "`if` is not one call");
        assert!(shape("e").forward.is_none() && !shape("e").simple, "two statements");
        let chained = shape("f").forward.map(|call| &extracted.calls[call].callee);
        assert_eq!(chained, Some(&Callee::Unknown("h".into())), "the outermost call is `.h()`");
        assert!(shape("K.m.local").nested && !shape("K.m").nested, "a local function");
    }

    #[test]
    fn lambdas_scope_their_calls_and_hide_this() {
        let src = "class R {\n    fun save(x: Int) = x\n    fun all(xs: List<Int>) = xs.forEach { v -> save(v); this.save(v) }\n    fun one() = save(1)\n}\n";
        let extracted = extract_one(src);
        let saves: Vec<&Call> =
            extracted.calls.iter().filter(|call| call.callee == implicit("save")).collect();
        assert_eq!(saves.iter().map(|call| call.scoped).collect::<Vec<_>>(), vec![true, false]);
        call(&extracted, &Callee::Unknown("save".into()));
        let lambda = &extracted.info.scopes[saves[0].scope];
        assert!(lambda.bindings.contains_key("v") && lambda.bindings.contains_key("it"), "params");
    }

    #[test]
    fn what_the_grammar_cannot_read_is_skipped() {
        assert!(extract("A.kt", "class (", &Config::default()).is_err(), "a syntax error");
        let swallowed = "class A(b: B) : I by b {\n    fun f() = 1\n}\n";
        let err = extract("A.kt", swallowed, &Config::default()).expect_err("misread");
        assert!(format!("{err:#}").contains("misreads"), "the body parsed as a lambda: {err:#}");
        assert!(extract("A.kt", "class A(b: B) : I by b\n", &Config::default()).is_ok(), "no body");
    }

    #[test]
    fn outside_callers_exempt_a_file() {
        let src = "@file:JvmName(\"Utils\")\npackage a\nfun f() = 1\nclass C(val x: Int)\n";
        let extracted = extract_one(src);
        assert!(function(&extracted, "f").by_convention, "Java calls it as Utils.f");
        assert!(function(&extracted, "C.constructor").by_convention, "and builds C");
        let platform = extract_one(
            "expect fun p(): Int\nexternal fun n()\nactual class A {\n    fun m() = 1\n}\n",
        );
        assert!(platform.functions.iter().all(|function| function.by_convention), "all of them");
    }
}
