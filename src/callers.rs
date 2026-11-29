//! Call sites resolved to repository functions, and the precision guards
//! every caller-counting check shares. `const-param` and `pass-through` add
//! their own methods to [`Callers`] in their modules.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::calls::{Call, Callee, FnId, FnKind};
use crate::config::{matches_any, Config};
use crate::index::{ClassId, Index, Keep};
use crate::resolve::{Resolver, Target};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Calls {
    pub prod: usize,
    pub test: usize,
}

/// Where a method name leads from a class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup {
    Found(FnId),
    /// Somewhere along the way a base, or the name itself, is ambiguous.
    Unknown,
    Missing,
}

/// A call resolved to a repository function, with how many leading
/// parameters the call binds implicitly (`self` or `cls`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Site {
    pub(crate) call: usize,
    pub(crate) skip: usize,
}

pub struct Callers<'a> {
    pub(crate) index: &'a Index,
    resolver: Resolver<'a>,
    /// Each class's bases in order; `None` for one we cannot follow.
    /// `object`, `ABC`, `Protocol` and `Generic` are left out.
    bases: Vec<Vec<Option<ClassId>>>,
    protocols: HashSet<ClassId>,
    /// Methods by class and name; `None` when the name is defined twice.
    methods: HashMap<(ClassId, &'a str), Option<FnId>>,
    /// Methods some subclass redefines: `self.m()` may land on the override.
    overridden: HashSet<FnId>,
    reexported: HashSet<FnId>,
    /// Functions of a module or class `getattr` reads a computed name from.
    dynamic: HashSet<FnId>,
    /// How many functions carry each name.
    named: HashMap<&'a str, usize>,
    pub(crate) sites: Vec<Vec<Site>>,
    /// Calls we could not resolve, by the name they call.
    pub(crate) possible: HashMap<&'a str, Vec<usize>>,
}

impl<'a> Callers<'a> {
    pub(crate) fn new(index: &'a Index) -> Self {
        let resolver = Resolver::new(index);
        let mut protocols = HashSet::new();
        let bases = index
            .classes
            .iter()
            .enumerate()
            .map(|(id, class)| {
                let mut bases = Vec::new();
                for base in &class.bases {
                    match resolver.dotted(class.file, base) {
                        Target::Class(parent) => bases.push(Some(parent)),
                        Target::Protocol => {
                            protocols.insert(id);
                        }
                        Target::Abc | Target::Object => {}
                        _ => bases.push(None),
                    }
                }
                bases
            })
            .collect();
        let mut methods = HashMap::new();
        let mut named: HashMap<&str, usize> = HashMap::new();
        for (id, function) in index.functions.iter().enumerate() {
            *named.entry(function.name.as_str()).or_default() += 1;
            if let Some(class) = function.class {
                methods
                    .entry((class, function.name.as_str()))
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(id));
            }
        }
        let reexported = index
            .files
            .iter()
            .filter(|file| file.is_init)
            .flat_map(|file| file.bindings.values())
            .filter_map(|binding| match resolver.binding(binding) {
                Target::Function(id) => Some(id),
                _ => None,
            })
            .collect();
        let mut check = Self {
            index,
            resolver,
            bases,
            protocols,
            methods,
            overridden: HashSet::new(),
            reexported,
            dynamic: HashSet::new(),
            named,
            sites: vec![Vec::new(); index.functions.len()],
            possible: HashMap::new(),
        };
        check.overridden = check.find_overridden();
        check.dynamic = check.find_dynamic();
        for (id, call) in index.calls.iter().enumerate() {
            match check.resolve_call(call) {
                Resolved::Function(function, skip) => {
                    check.sites[function].push(Site { call: id, skip });
                }
                Resolved::Possible(name) => check.possible.entry(name).or_default().push(id),
                Resolved::Nothing => {}
            }
        }
        check
    }

    fn find_overridden(&self) -> HashSet<FnId> {
        let mut overridden = HashSet::new();
        for function in &self.index.functions {
            let Some(class) = function.class else { continue };
            for ancestor in self.ancestors(class) {
                if let Some(Some(id)) = self.methods.get(&(ancestor, function.name.as_str())) {
                    overridden.insert(*id);
                }
            }
        }
        // Kotlin: an overridable member that some `override` matches by name.
        // The hierarchy between them may run through a typed receiver or a
        // supertype outside the repository.
        let functions = &self.index.functions;
        let spelled: HashSet<&str> = functions
            .iter()
            .filter(|function| function.overrides == Some(true))
            .map(|function| function.name.as_str())
            .collect();
        let open = functions.iter().enumerate().filter(|(_, function)| function.open);
        overridden
            .extend(open.filter(|(_, f)| spelled.contains(f.name.as_str())).map(|(id, _)| id));
        overridden
    }

    fn find_dynamic(&self) -> HashSet<FnId> {
        let mut files = HashSet::new();
        let mut classes = HashSet::new();
        for (file, scope, parts) in &self.index.dynamic {
            match self.resolve_parts(*file, *scope, parts) {
                Target::Module(module) => files.extend(self.resolver.module_file(&module)),
                Target::Class(class) => {
                    classes.insert(class);
                }
                _ => {}
            }
        }
        let functions = self.index.functions.iter().enumerate();
        functions
            .filter(|(_, f)| match f.class {
                Some(class) => classes.contains(&class),
                None => files.contains(&f.file),
            })
            .map(|(id, _)| id)
            .collect()
    }

    /// Every resolved class above `class`.
    fn ancestors(&self, class: ClassId) -> Vec<ClassId> {
        let mut seen = HashSet::from([class]);
        let mut stack = vec![class];
        let mut out = Vec::new();
        while let Some(current) = stack.pop() {
            for &parent in self.bases[current].iter().flatten() {
                if seen.insert(parent) {
                    out.push(parent);
                    stack.push(parent);
                }
            }
        }
        out
    }

    /// `name` on `class`, then along its bases in order, as Python's MRO would
    /// find it in a single-inheritance chain. An unfollowable base ends the
    /// search as unknown: it may define the name.
    fn lookup(&self, class: ClassId, name: &str, depth: usize) -> Lookup {
        match self.methods.get(&(class, name)) {
            Some(Some(id)) => return Lookup::Found(*id),
            Some(None) => return Lookup::Unknown,
            None => {}
        }
        self.lookup_bases(class, name, depth)
    }

    pub(crate) fn lookup_bases(&self, class: ClassId, name: &str, depth: usize) -> Lookup {
        if depth > 32 {
            return Lookup::Unknown;
        }
        for base in &self.bases[class] {
            match base.map(|base| self.lookup(base, name, depth + 1)) {
                None | Some(Lookup::Unknown) => return Lookup::Unknown,
                Some(Lookup::Found(id)) => return Lookup::Found(id),
                Some(Lookup::Missing) => {}
            }
        }
        Lookup::Missing
    }

    /// A bare name as Python looks it up from `scope`: enclosing function
    /// bodies (not class bodies), then the module.
    fn resolve_name(&self, file: usize, mut scope: usize, name: &str) -> Target {
        let scopes = &self.index.files[file].scopes;
        while scope != 0 {
            let current = &scopes[scope];
            // A Python class body is not a scope its methods see; a Kotlin
            // one is, and a property there hides the package's name.
            if current.class.is_none() || self.index.files[file].package.is_some() {
                match (current.defs.get(name), current.bindings.get(name)) {
                    (Some(Some(id)), None) => return Target::Function(*id),
                    (None, Some(Some(binding))) => return self.resolver.binding(binding),
                    (None, None) => {}
                    _ => return Target::Unknown,
                }
            }
            scope = current.parent;
        }
        self.resolver.local(file, name)
    }

    /// Whether `name` is bound anywhere Python would look it up from `scope`.
    /// An unknown name nothing binds is a builtin.
    fn binds(&self, file: usize, mut scope: usize, name: &str) -> bool {
        let info = &self.index.files[file];
        while scope != 0 {
            let current = &info.scopes[scope];
            if current.class.is_none()
                && (current.defs.contains_key(name) || current.bindings.contains_key(name))
            {
                return true;
            }
            scope = current.parent;
        }
        info.top.contains_key(name) || info.bindings.contains_key(name)
    }

    pub(crate) fn resolve_parts(&self, file: usize, scope: usize, parts: &[String]) -> Target {
        let Some((head, rest)) = parts.split_first() else { return Target::Unknown };
        let head = self.resolve_name(file, scope, head);
        rest.iter().fold(head, |target, part| self.resolver.member(target, part))
    }

    /// A Kotlin bare call, looked up as Kotlin does: enclosing function and
    /// lambda scopes, each enclosing class through an implicit `this`, then
    /// the file, its package and its imports.
    fn resolve_implicit(&self, call: &'a Call, name: &'a str) -> Resolved<'a> {
        let scopes = &self.index.files[call.file].scopes;
        let mut scope = call.scope;
        while scope != 0 {
            let current = &scopes[scope];
            let local = (current.defs.get(name), current.bindings.get(name));
            match (current.class, local) {
                (None, (Some(Some(id)), None)) => return Resolved::Function(*id, 0),
                (Some(class), (None, None)) => match self.lookup(class, name, 0) {
                    Lookup::Found(id) => return Resolved::Function(id, 0),
                    Lookup::Unknown => return Resolved::Possible(name),
                    Lookup::Missing => {}
                },
                (_, (None, None)) => {}
                // A parameter, a local or a property of that name is called.
                _ => return Resolved::Possible(name),
            }
            scope = current.parent;
        }
        match self.resolver.local(call.file, name) {
            Target::Function(id) => Resolved::Function(id, 0),
            Target::Class(class) => self.constructor(class),
            Target::Unknown
                if self.index.files[call.file].has_star_import
                    || self.index.files[call.file].bindings.contains_key(name)
                    || self.index.files[call.file].top.contains_key(name)
                    || self.resolver.package_declares(call.file, name) =>
            {
                Resolved::Possible(name)
            }
            _ => Resolved::Nothing,
        }
    }

    /// `Class(...)`: Python finds `__init__` along the bases; a Kotlin
    /// constructor is never inherited.
    fn constructor(&self, class: ClassId) -> Resolved<'a> {
        let own = self.methods.get(&(class, "__init__")).copied();
        let lookup = match (self.index.classes[class].declared_abstract, own) {
            (Some(_), Some(Some(id))) => Lookup::Found(id),
            (Some(_), Some(None)) => Lookup::Unknown,
            (Some(_), None) => Lookup::Missing,
            (None, _) => self.lookup(class, "__init__", 0),
        };
        match lookup {
            Lookup::Found(id) => {
                let receiver = self.index.functions[id].kind != FnKind::StaticMethod;
                Resolved::Function(id, usize::from(receiver))
            }
            Lookup::Unknown => Resolved::Possible("__init__"),
            Lookup::Missing => Resolved::Nothing,
        }
    }

    pub(crate) fn resolve_call(&self, call: &'a Call) -> Resolved<'a> {
        let init = |class: ClassId| self.constructor(class);
        let method = |lookup: Lookup, name: &'a str, bound: bool| match lookup {
            Lookup::Found(id) => {
                let receiver = match self.index.functions[id].kind {
                    FnKind::Method => bound,
                    FnKind::ClassMethod => true,
                    FnKind::StaticMethod | FnKind::Function => false,
                };
                Resolved::Function(id, usize::from(receiver))
            }
            Lookup::Unknown | Lookup::Missing => Resolved::Possible(name),
        };
        match &call.callee {
            Callee::Name(name) => match self.resolve_name(call.file, call.scope, name) {
                Target::Function(id) => Resolved::Function(id, 0),
                Target::Class(class) => init(class),
                // A star import may have brought the name in, or an import or
                // definition binds it to something we cannot pin down.
                Target::Unknown
                    if self.index.files[call.file].has_star_import
                        || self.binds(call.file, call.scope, name) =>
                {
                    Resolved::Possible(name)
                }
                _ => Resolved::Nothing,
            },
            Callee::Implicit(name) => match self.resolve_implicit(call, name) {
                // Inside a lambda or an extension function a receiver we
                // cannot see may take the call, unless no other function
                // has the name. A constructor is called by its class's
                // name, which no member shares.
                Resolved::Function(id, _)
                    if call.scoped
                        && self.index.functions[id].name == *name
                        && self.named[name.as_str()] > 1 =>
                {
                    Resolved::Possible(name)
                }
                Resolved::Nothing if call.scoped => Resolved::Possible(name),
                resolved => resolved,
            },
            Callee::Dotted(parts, name) => match self.resolver.qualified(parts, name) {
                Some(Target::Function(id)) => Resolved::Function(id, 0),
                Some(Target::Class(class)) => init(class),
                Some(_) => Resolved::Possible(name),
                None => match self.resolve_parts(call.file, call.scope, parts) {
                    object @ Target::Module(_) => match self.resolver.member(object, name) {
                        Target::Function(id) => Resolved::Function(id, 0),
                        Target::Class(class) => init(class),
                        _ => Resolved::Nothing,
                    },
                    Target::Class(class) => method(self.lookup(class, name, 0), name, false),
                    Target::External => Resolved::Nothing,
                    _ => Resolved::Possible(name),
                },
            },
            Callee::SelfMethod(class, name) => method(self.lookup(*class, name, 0), name, true),
            Callee::Super(class, name) => method(self.lookup_bases(*class, name, 0), name, true),
            Callee::Unknown(name) => Resolved::Possible(name),
        }
    }

    /// Precision guards that do not depend on the call sites' values.
    pub(crate) fn exempt(&self, id: FnId, config: &Config) -> bool {
        self.guarded(id, config) || self.overrides(id)
    }

    /// A method a base may define: an override, or a method of a class with a
    /// base we cannot follow.
    pub(crate) fn overrides(&self, id: FnId) -> bool {
        let function = &self.index.functions[id];
        function.overrides.unwrap_or_else(|| {
            function
                .class
                .is_some_and(|class| self.lookup_bases(class, &function.name, 0) != Lookup::Missing)
        })
    }

    /// Every guard of [`Self::exempt`] but [`Self::overrides`].
    pub(crate) fn guarded(&self, id: FnId, config: &Config) -> bool {
        let function = &self.index.functions[id];
        let file = &self.index.files[function.file];
        let name = function.name.as_str();
        let is_dunder = name.starts_with("__") && name.ends_with("__");
        // A constructor is called by its class's name.
        let called_as = match function.class {
            Some(class) if name == "__init__" => self.index.classes[class].name.as_str(),
            _ => name,
        };
        file.is_test
            || file.evidence_only
            || function.keep == Keep::WithReason
            || function.decorators.iter().any(|decorator| !ignored(decorator, config))
            || function.is_abstract
            || (is_dunder && name != "__init__")
            || function.by_convention
            || self.index.elsewhere.contains(called_as)
            || self.index.all_names.contains(name)
            || self.index.strings.contains(name)
            || self.index.refs.contains(name)
            // A class passed around is instantiated where we cannot see.
            || (name == "__init__"
                && function.class.is_some_and(|class| {
                    self.index.refs.contains(&self.index.classes[class].name)
                }))
            || self.reexported.contains(&id)
            || self.overridden.contains(&id)
            || self.dynamic.contains(&id)
            || matches_any(&file.relative, &config.public)
            || function.class.is_some_and(|class| self.protocols.contains(&class))
    }

    /// The function a `[project.scripts]` or `[project.entry-points]` value
    /// (`pkg.cli:main`, `pkg.cli:App.run`) names.
    pub(crate) fn entry_point(&self, value: &str) -> Option<FnId> {
        let value = value.split('[').next().unwrap_or(value).trim();
        let (module, attr) = value.split_once(':')?;
        let target = attr
            .trim()
            .split('.')
            .fold(Target::Module(module.trim().to_owned()), |target, part| {
                self.resolver.member(target, part)
            });
        match target {
            Target::Function(id) => Some(id),
            _ => None,
        }
    }
}

/// A decorator `ignore-decorators` lists, by its dotted name or a dotted suffix
/// of it: `cache` covers `functools.cache`.
fn ignored(decorator: &str, config: &Config) -> bool {
    !decorator.is_empty()
        && config.ignore_decorators.iter().any(|entry| {
            decorator == entry
                || decorator.strip_suffix(entry.as_str()).is_some_and(|rest| rest.ends_with('.'))
        })
}

pub(crate) enum Resolved<'a> {
    Function(FnId, usize),
    Possible(&'a str),
    Nothing,
}

/// `path:line` sites for a suggestion: up to three, then `+N more`.
pub(crate) fn listed(sites: &[String]) -> String {
    let mut listed: Vec<String> = sites.iter().take(3).cloned().collect();
    if sites.len() > 3 {
        listed.push(format!("+{} more", sites.len() - 3));
    }
    listed.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::SourcePath;
    use crate::index::Parsed;

    /// Index Kotlin `files` and describe how each call resolves, as
    /// `<line>: <qualname>`, `<line>: ?<name>` (possible) or `<line>: -`.
    fn resolutions(files: &[(&str, &str)], within: &str) -> Vec<String> {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut paths = Vec::new();
        for (relative, source) in files {
            let path = dir.path().join(relative);
            std::fs::create_dir_all(path.parent().expect("has parent")).expect("mkdir");
            std::fs::write(&path, source).expect("write");
            paths.push(SourcePath { path, relative: (*relative).to_owned() });
        }
        let [_, index] = Parsed::new(&paths, &[], &Config::default()).into_indexes(&HashSet::new());
        let callers = Callers::new(&index);
        let mut found = Vec::new();
        for call in &index.calls {
            if index.files[call.file].relative != within {
                continue;
            }
            let resolved = match callers.resolve_call(call) {
                Resolved::Function(id, skip) => {
                    assert_eq!(skip, 0, "a Kotlin call binds no receiver parameter");
                    index.functions[id].qualname.clone()
                }
                Resolved::Possible(name) => format!("?{name}"),
                Resolved::Nothing => "-".to_owned(),
            };
            found.push(format!("{}: {resolved}", call.line));
        }
        found
    }

    #[test]
    fn kotlin_names_resolve_through_the_package_and_imports() {
        let files = [
            ("a/One.kt", "package a\nfun helper(x: Int) = x\nfun twice(x: Int) = x\nclass Box(val v: Int)\n"),
            ("a/Two.kt", "package a\nfun twice(x: String) = x\n"),
            ("b/Lib.kt", "package b\nfun far(x: Int) = x\nobject Reg {\n    fun add(x: Int) = x\n}\n"),
            (
                "a/Use.kt",
                "package a\nimport b.far as distant\nimport b.Reg\nimport java.util.Objects\n\
                 fun use(x: Int) {\n    helper(x)\n    twice(x)\n    distant(x)\n    far(x)\n    Reg.add(x)\n    Box(x)\n    println(x)\n    Objects.hash(x)\n    b.far(x)\n    a.Box(x)\n    x.helper(1)\n}\n",
            ),
        ];
        assert_eq!(
            resolutions(&files, "a/Use.kt"),
            vec![
                "6: helper",   // same package, another file
                "7: ?twice",   // declared twice in the package: an overload
                "8: far",      // through the import alias
                "9: -",        // not imported: not visible here
                "10: Reg.add", // an object's member
                "11: Box.constructor",
                "12: -",   // the standard library
                "13: -",   // an import from outside the repository
                "14: far", // fully qualified
                "15: Box.constructor",
                "16: ?helper", // a receiver we cannot type
            ],
            "resolution"
        );
    }

    #[test]
    fn kotlin_bare_calls_try_the_class_first() {
        let files = [(
            "a/Svc.kt",
            "package a\nimport ext.Base\nfun log(x: Int) = x\nfun save(x: Int) = x\nopen class Parent {\n    fun inherited() = 1\n}\nclass Svc(private val hook: () -> Unit) : Parent() {\n    fun save(x: Int) = x\n    fun run(cb: () -> Unit) {\n        save(1)\n        this.save(2)\n        inherited()\n        log(3)\n        cb()\n        hook()\n        make()\n        Svc.make()\n    }\n    companion object {\n        fun make() = 1\n    }\n}\nclass Outside : Base() {\n    fun go() {\n        log(1)\n        own()\n    }\n    fun own() = 1\n}\n",
        )];
        assert_eq!(
            resolutions(&files, "a/Svc.kt"),
            vec![
                "8: -",         // Parent() has no declared constructor
                "11: Svc.save", // the member hides the top-level function
                "12: Svc.save",
                "13: Parent.inherited",
                "14: log",
                "15: ?cb",      // a parameter is called
                "16: ?hook",    // so is a property
                "17: Svc.make", // a companion member, bare
                "18: Svc.make", // and through the class name
                "24: ?Base",    // read in the class's scope, where line 26's rule applies
                "26: ?log",     // which may declare `log` itself
                "27: Outside.own",
            ],
            "resolution"
        );
    }

    #[test]
    fn kotlin_scoped_calls_resolve_only_to_a_unique_name() {
        let files = [(
            "a/M.kt",
            "package a\nimport r.*\nclass Repo {\n    fun save(x: Int) = x\n}\nfun save(x: Int) = x\nfun only(x: Int) = x\nfun use(repo: Repo, xs: List<Int>) {\n    repo.apply { save(1) }\n    xs.forEach { only(it) }\n    xs.forEach { missing(it) }\n    missing(2)\n}\nfun Repo.more() = save(3)\nclass Box(val v: Int)\nfun boxes(xs: List<Int>) = xs.map { Box(it) }\n",
        )];
        assert_eq!(
            resolutions(&files, "a/M.kt"),
            vec![
                "9: ?save", // the lambda's receiver may be the Repo
                "9: ?apply",
                "10: only", // no other function has the name
                "10: ?forEach",
                "11: ?missing",
                "11: ?forEach",
                "12: -", // `r` is not a repository package: its star import brings nothing
                "14: ?save", // an extension's receiver takes the call
                "16: Box.constructor", // no receiver has a member called `Box`
                "16: ?map",
            ],
            "resolution"
        );
    }

    #[test]
    fn a_star_import_of_a_repository_package_makes_names_unknown() {
        let files = [
            ("a/Lib.kt", "package a\nfun far(x: Int) = x\n"),
            ("b/Use.kt", "package b\nimport a.*\nfun near(x: Int) = x\nfun use() {\n    far(1)\n    near(2)\n}\n"),
        ];
        assert_eq!(resolutions(&files, "b/Use.kt"), vec!["5: ?far", "6: near"], "resolution");
    }

    /// Gate A of `docs/plans/BUILD_PROMPT_KOTLIN.md`: how much of each
    /// repository under `target/kotlin-probe/repos/` the extractor reads and
    /// resolves. Run with `cargo test --release probe -- --ignored --nocapture`.
    #[test]
    #[ignore = "measures the repositories under target/kotlin-probe/repos"]
    fn probe_kotlin_repositories() {
        let repos =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/kotlin-probe/repos");
        let mut repos: Vec<_> = std::fs::read_dir(&repos)
            .expect("target/kotlin-probe/repos exists")
            .map(|entry| entry.expect("readable").path())
            .collect();
        repos.sort();
        for repo in repos {
            let config = Config::default();
            let tree = crate::discovery::discover(&repo, &[]).expect("walks");
            let kt =
                tree.files.iter().filter(|file| crate::config::is_kotlin(&file.relative)).count();
            let parsed = Parsed::new(&tree.files, &tree.projects, &config);
            let [_, index] = parsed.into_indexes(&tree.jvm_words);
            let callers = Callers::new(&index);
            let classes: HashMap<&str, &crate::index::Class> =
                index.classes.iter().map(|class| (class.name.as_str(), class)).collect();
            // Roughly, every `name: Type` a file declares: constructor
            // properties and parameters among them.
            let declared: Vec<HashMap<String, String>> = index
                .files
                .iter()
                .map(|file| {
                    let text =
                        std::fs::read_to_string(repo.join(&file.relative)).unwrap_or_default();
                    let mut types = HashMap::new();
                    for (colon, _) in text.match_indices(": ") {
                        let name =
                            text[..colon].rsplit(|c: char| !(c.is_alphanumeric() || c == '_'));
                        let after =
                            text[colon + 2..].split(|c: char| !(c.is_alphanumeric() || c == '_'));
                        if let (Some(name), Some(ty)) =
                            (name.into_iter().next(), after.into_iter().next())
                        {
                            types.insert(name.to_owned(), ty.to_owned());
                        }
                    }
                    types
                })
                .collect();
            let (mut resolved, mut possible, mut dropped) = (0, 0, 0);
            let (mut typed, mut typed_member, mut scoped) = (0, 0, 0);
            for call in &index.calls {
                match callers.resolve_call(call) {
                    Resolved::Function(..) => resolved += 1,
                    Resolved::Nothing => dropped += 1,
                    Resolved::Possible(_) => {
                        possible += 1;
                        scoped +=
                            usize::from(matches!(call.callee, Callee::Implicit(_)) && call.scoped);
                        let Callee::Dotted(parts, name) = &call.callee else { continue };
                        let [receiver] = &parts[..] else { continue };
                        let class = declared[call.file]
                            .get(receiver)
                            .and_then(|ty| classes.get(ty.as_str()));
                        typed += usize::from(class.is_some());
                        typed_member +=
                            usize::from(class.is_some_and(|class| class.methods.contains(name)));
                    }
                }
            }
            println!(
                "{}: .kt files {kt}, parsed {}, skipped {}; functions {}, classes {}; calls {}: resolved {resolved}, possible {possible}, dropped {dropped}; of the possible: {typed} through a receiver declared with a repository type ({typed_member} of them name a member that type declares), {scoped} bare calls held back inside a lambda or extension",
                repo.file_name().expect("named").to_string_lossy(),
                index.files.len(),
                kt - index.files.len(),
                index.functions.len(),
                index.classes.len(),
                index.calls.len(),
            );
        }
    }
}
