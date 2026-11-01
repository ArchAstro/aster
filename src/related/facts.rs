//! Per-file facts extracted from a syntax tree: the definitions a file
//! contains, the names each one refers to, and the files each one draws
//! those names from.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// Languages that resolve names against each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Family {
    Elixir,
    Js,
    Go,
    Python,
    Rust,
}

impl Family {
    /// The family a source file belongs to, by extension.
    pub fn of(path: &Path) -> Option<Family> {
        match path.extension()?.to_str()? {
            "ex" | "exs" => Some(Family::Elixir),
            "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Some(Family::Js),
            "go" => Some(Family::Go),
            "py" => Some(Family::Python),
            "rs" => Some(Family::Rust),
            _ => None,
        }
    }

    /// The family a project's plugin analyses, if any.
    pub fn of_plugin(plugin: &str) -> Option<Family> {
        match plugin {
            "elixir" => Some(Family::Elixir),
            "nodejs" => Some(Family::Js),
            "go" => Some(Family::Go),
            "python" => Some(Family::Python),
            "rust" => Some(Family::Rust),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefKind {
    Function,
    /// Reached through a value rather than an import (a method, a protocol
    /// or behaviour implementation), so callers need not name its file.
    Method,
    Type,
    Const,
    /// Expands at the call site; a change alters every user of the file.
    Macro,
    Test,
}

/// One definition, or the code of a file outside every definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Def {
    pub name: String,
    /// Other names the same definition is known by (`default`).
    pub aliases: Vec<String>,
    pub kind: DefKind,
    /// 1-based inclusive line span.
    pub lines: (usize, usize),
    /// Every identifier the definition mentions.
    pub refs: BTreeSet<String>,
    /// Calls qualified by the module they go to, as `(module, function)`.
    /// Only languages that set [`FileFacts::qualified`] fill this.
    pub calls: BTreeSet<(String, String)>,
    /// Names that may be dispatched on at run time: atoms, and functions
    /// called on a value (`handler.run()`).
    pub atoms: BTreeSet<String>,
    /// Unresolved specifiers of the files it draws names from: import
    /// specifiers, module names, package paths.
    pub uses: BTreeSet<String>,
    /// String literals that could name a file.
    pub strings: Vec<String>,
    /// The 1-based line each of [`Self::strings`] starts on.
    pub string_lines: Vec<u32>,
    /// Paths and globs the definition declares it reads with an
    /// `aster: reads` comment (see the `annotations` module).
    pub reads: Vec<String>,
    /// The string literals among them that name code to load: what
    /// `require`, `import()` and a module mock are given.
    pub loaded: BTreeSet<String>,
    /// Invoked by a framework or runtime rather than by name.
    pub callback: bool,
    /// Specifiers of files whose users reach this definition without naming
    /// its own file: the protocol and type of an Elixir `defimpl`.
    pub via: Vec<String>,
    /// The protocol an Elixir `defimpl` implements, for a public function of
    /// it. Calls to the protocol's function of the same name reach it; the
    /// type's users do not, unless the protocol is not in the workspace.
    pub protocol: Option<String>,
    /// The URL path pattern this definition serves, when it is a route
    /// declaration (`/orgs/:org/members`). Requests reach it by path, not
    /// by name.
    pub route: Option<String>,
    /// URL-like string literals (`/orgs/\0/members`, with `\0` standing
    /// for an interpolated part): the requests this definition may send.
    pub paths: Vec<String>,
    /// Reaches code it never names, and how: by listing an application's
    /// modules at run time, or by running the package's binary.
    #[serde(with = "static_str")]
    pub reflects: Option<Reason>,
    /// Test code in a file that also holds what it tests (a Rust
    /// `#[cfg(test)]` module): the definition counts as part of a test file
    /// though the file does not.
    pub in_test: bool,
    /// Type names in the definition's signature: what a caller receives
    /// from it or must hand to it. Only languages that set
    /// [`FileFacts::static_types`] fill this.
    pub signature: BTreeSet<String>,
    /// Type names in what the definition returns, with `Self` written out.
    /// `None` when the type is not fixed by the declaration (a type
    /// parameter, `impl Trait`) or the language does not say.
    pub returns: Option<Vec<String>>,
    /// Members called on what a call returns, as `(path, through, name)`:
    /// `name` is called on the result of calling `path`, after the
    /// methods in `through`, none of which change the type.
    pub results: Vec<(String, Vec<String>, String)>,
    /// Some value here has a type the definition does not fix: it has type
    /// parameters, takes `impl Trait` or `dyn Trait`, or is a trait's own
    /// method. What it calls on such a value depends on its caller.
    pub generic: bool,
    /// The trait this method implements, as a path. One the workspace does
    /// not declare may call the method without any code naming it: an
    /// operator, formatting, a conversion, the end of a scope.
    pub implements: Option<String>,
    /// The type a method belongs to.
    pub owner: Option<String>,
    /// Types this type takes methods from: what it extends or embeds.
    /// [`ANY_TYPE`] stands for one that cannot be named.
    pub supers: Vec<String>,
    /// A type whose methods are its own and its supers': a struct or a
    /// class, not an interface or an alias.
    pub concrete: bool,
    /// Names accessed on a value (`value.name`) whose type is not known.
    /// Only languages that set [`FileFacts::members`] fill this.
    pub members: BTreeSet<String>,
    /// Names accessed on a value of a type declared in this file's unit,
    /// as `(type, name)`: `this.name` in a class, `w.name` for a Go
    /// variable declared as `w *Worker`.
    pub typed: BTreeSet<(String, String)>,
    /// Names accessed on something imported, as `(specifier, name)`. A
    /// module from outside the workspace holds nothing declared in it, so
    /// the index keeps these only where the specifier resolves.
    pub outside: BTreeSet<(String, String)>,
    /// A message callback clause (`handle_call`, `handle_cast`,
    /// `handle_info`, `handle_continue`, a channel's `handle_in`) whose
    /// message pattern starts with a literal: the tag it accepts, written
    /// `a:name` for an atom and `s:text` for a string. `None` when any
    /// message can match it. Only Elixir fills this.
    pub accepts: Option<String>,
    /// Tags of the messages this definition sends with a literal head
    /// (`GenServer.call(pid, {:tag, x})`), in the same form as
    /// [`Self::accepts`].
    pub sends: BTreeSet<String>,
    /// Sends a message whose head is not a literal, or hands one to a
    /// broadcast: it may send any message.
    pub sends_any: bool,
    /// Modules handed to a function as a plain argument (`Wrapper.deliver(Mod,
    /// msg)`, `GenServer.stop(Mod)`), other than to one that starts a process
    /// or builds a child specification. The callee may send to `Mod`. Only
    /// Elixir fills this.
    pub hands_over: BTreeSet<String>,
    /// Modules named other than as the receiver of a call (`%Mod{}`, an
    /// argument, a child spec). Only Elixir fills this.
    pub bare: BTreeSet<String>,
    /// The behaviours the definition's module takes on: what an Elixir
    /// module `use`s or declares with `@behaviour`. A dispatch rule (see
    /// [`DispatchRule`]) matches a callback by these and by
    /// [`Self::implements`].
    #[serde(default)]
    pub behaviours: Vec<String>,
    /// The code of a module body outside its definitions, for a module that
    /// does not hold its whole file (a nested `defmodule`, or one of several
    /// in a file). [`Self::name`] is the module. It runs in each definition
    /// inside its lines, and its users are those that name the module, not
    /// every user of the file.
    #[serde(default)]
    pub body: bool,
    /// An Elixir module attribute (`@name value`); [`Self::name`] is
    /// `@name`. The definitions that read `@name` reach it. One nothing in
    /// its file reads is read at compile time by a macro, and counts as
    /// code of the whole file.
    #[serde(default)]
    pub attribute: bool,
}

/// A fixed explanation. An alias keeps serde from tying the lifetime of
/// deserialized input to `'static`; see [`static_str`].
pub type Reason = &'static str;

/// A super type that cannot be named: a mixin call, a type from elsewhere.
pub const ANY_TYPE: &str = "*";

impl Def {
    pub fn new(name: impl Into<String>, kind: DefKind, lines: (usize, usize)) -> Self {
        Self {
            name: name.into(),
            aliases: Vec::new(),
            kind,
            lines,
            refs: BTreeSet::new(),
            calls: BTreeSet::new(),
            atoms: BTreeSet::new(),
            uses: BTreeSet::new(),
            strings: Vec::new(),
            string_lines: Vec::new(),
            reads: Vec::new(),
            loaded: BTreeSet::new(),
            callback: false,
            via: Vec::new(),
            protocol: None,
            route: None,
            paths: Vec::new(),
            reflects: None,
            in_test: false,
            signature: BTreeSet::new(),
            returns: None,
            results: Vec::new(),
            generic: false,
            implements: None,
            owner: None,
            supers: Vec::new(),
            concrete: false,
            members: BTreeSet::new(),
            typed: BTreeSet::new(),
            outside: BTreeSet::new(),
            accepts: None,
            sends: BTreeSet::new(),
            sends_any: false,
            hands_over: BTreeSet::new(),
            bare: BTreeSet::new(),
            behaviours: Vec::new(),
            body: false,
            attribute: false,
        }
    }

    pub fn is_test(&self) -> bool {
        self.kind == DefKind::Test
    }

    /// Record a string literal when it could name a file.
    pub fn string(&mut self, text: &str, line: usize) {
        if text.len() <= 4000 && (text.contains('.') || text.contains('/')) {
            self.strings.push(text.to_string());
            self.string_lines.push(line as u32);
        }
    }
}

/// How one source line maps onto the file's definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineClass {
    /// Blank, comment or documentation.
    Inert,
    /// Code outside every definition.
    Top,
    /// Inside the definition with this index.
    Def(u32),
    /// On the import with this index.
    Import(u32),
}

/// A statement that brings names into the file. Changing one matters to the
/// definitions that use those names, not to the whole file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportLine {
    /// 1-based inclusive line span.
    pub lines: (usize, usize),
    /// Local names it binds.
    pub names: Vec<String>,
    /// Specifiers it brings in.
    pub specs: Vec<String>,
    /// Punctuation around a group of imports; a change to it alone means
    /// nothing.
    pub structural: bool,
}

/// A `mod name;` declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Submodule {
    /// Inline modules the declaration sits in.
    pub inline: Vec<String>,
    pub name: String,
    /// Declared under `#[cfg(test)]`: the file is test code.
    pub test: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFacts {
    pub family: Family,
    pub defs: Vec<Def>,
    /// Code outside every definition, as a nameless definition.
    pub top: Def,
    /// Specifiers this file re-exports: importers of this file use them too.
    pub reexports: Vec<String>,
    /// Specifiers every definition in the file uses (wildcard imports).
    pub uses_all: Vec<String>,
    /// Elixir modules defined here, or the Go package name.
    pub modules: Vec<String>,
    /// Import statements outside every definition.
    pub imports: Vec<ImportLine>,
    /// Go imports as `(alias, path)`; the qualifier of an unaliased import
    /// is only known once the imported package has been read.
    pub go_imports: Vec<(Option<String>, String)>,
    pub line_class: Vec<LineClass>,
    /// `aster:` directives found in comments.
    pub annotations: Vec<super::annotations::Annotation>,
    pub is_test_file: bool,
    /// Calls into other files are qualified by module (`Module.function`),
    /// so a bare name refers to this file or to something it imports, and
    /// two modules' functions of the same name are told apart.
    pub qualified: bool,
    /// Member accesses are recorded apart from other names (see
    /// [`Def::members`]), so a method is matched against those alone
    /// rather than against every identifier of the same name.
    pub members: bool,
    /// Code runs only once something imports its file, so a test can be
    /// affected only by files its own imports lead to. Not so where a whole
    /// application is loaded at once (Elixir).
    pub loads_by_import: bool,
    /// Loads a file whose name is computed, so what the file brings into a
    /// process cannot be listed.
    pub open_loads: bool,
    /// The type a member is accessed on is declared in a file this one
    /// uses, not only in its own unit (Rust, where types are imported).
    pub types_by_import: bool,
    /// Types are static: a method runs only where the value's type, or a
    /// trait it is called through, is known, so a caller's file leads (by
    /// what it uses, however indirectly) to the file of one or the other.
    pub static_types: bool,
    /// A macro is in scope by its bare name wherever it was exported to, so
    /// its users are found by name rather than through an import.
    pub macros_by_name: bool,
    /// Specifiers the file brings into scope without any definition naming
    /// them (a Rust trait imported for its methods). The file loads them;
    /// which definitions use them shows in what those definitions call.
    pub brings: Vec<String>,
    /// `mod name;` declarations: modules of this file kept in other files.
    pub submodules: Vec<Submodule>,
    /// Files a test runner's configuration tells it to load before every
    /// test (`setupFiles`), as specifiers relative to this file.
    pub preloads: Vec<String>,
    /// Nothing outside the file's unit can name what a test file declares
    /// (Go's `_test.go`).
    pub tests_private: bool,
    /// Loads code by a computed name, which no static analysis can follow.
    #[serde(with = "static_str")]
    pub dynamic: Option<Reason>,
    /// `//go:embed` patterns, relative to the file's directory, with the
    /// definition each one fills.
    pub embeds: Vec<(String, Owner)>,
    pub parse_error: bool,
    /// A definition nothing in the workspace names is never called: nothing
    /// in this file registers a module as a callback module or expands
    /// into calls (Elixir, with no `@behaviour`, `@impl`, `@derive`,
    /// `defimpl` or `defprotocol`), and each module in [`Self::uses`] is
    /// inert (`[affected.related] inert_uses`).
    #[serde(default)]
    pub unnamed_is_dead: bool,
    /// Modules the file's modules `use` (Elixir). Whether a `use` can call
    /// back into the module is config, so it is decided when the facts are
    /// read, not when they are extracted and cached.
    #[serde(default)]
    pub uses: Vec<String>,
    /// For a file whose code lists modules at run time (see
    /// [`Def::reflects`]), the function names it may look for on the
    /// modules it finds: every atom the file holds and every function it
    /// calls on a value. A change elsewhere that edits only functions of
    /// other names cannot change what it finds. `None` when it may look
    /// for any name (`apply` with a computed function, a module's list of
    /// functions), or when nothing in the file lists modules.
    #[serde(default)]
    pub probes: Option<BTreeSet<String>>,
}

impl FileFacts {
    pub fn new(family: Family) -> Self {
        Self {
            family,
            defs: Vec::new(),
            top: Def::new("", DefKind::Const, (0, 0)),
            reexports: Vec::new(),
            uses_all: Vec::new(),
            modules: Vec::new(),
            imports: Vec::new(),
            go_imports: Vec::new(),
            line_class: Vec::new(),
            annotations: Vec::new(),
            is_test_file: false,
            qualified: false,
            members: false,
            loads_by_import: false,
            open_loads: false,
            preloads: Vec::new(),
            types_by_import: false,
            static_types: false,
            macros_by_name: false,
            brings: Vec::new(),
            submodules: Vec::new(),
            tests_private: false,
            dynamic: None,
            embeds: Vec::new(),
            parse_error: false,
            unnamed_is_dead: false,
            uses: Vec::new(),
            probes: None,
        }
    }

    /// Classify each line once every definition is known. `inert` holds the
    /// byte ranges of comments and documentation.
    pub fn classify_lines(&mut self, source: &str, inert: &[(usize, usize)]) {
        let mut mask = vec![false; source.len()];
        for &(start, end) in inert {
            for flag in &mut mask[start.min(source.len())..end.min(source.len())] {
                *flag = true;
            }
        }
        let mut classes = Vec::new();
        let mut offset = 0;
        for (index, line) in source.split('\n').enumerate() {
            let number = index + 1;
            let inert_line = line
                .bytes()
                .enumerate()
                .all(|(i, b)| b.is_ascii_whitespace() || mask[offset + i]);
            offset += line.len() + 1;
            if inert_line {
                classes.push(LineClass::Inert);
                continue;
            }
            // The innermost definition containing the line.
            let owner = self
                .defs
                .iter()
                .enumerate()
                .filter(|(_, d)| d.lines.0 <= number && number <= d.lines.1)
                .min_by_key(|(_, d)| d.lines.1 - d.lines.0);
            let import = self
                .imports
                .iter()
                .enumerate()
                .filter(|(_, i)| i.lines.0 <= number && number <= i.lines.1)
                .min_by_key(|(_, i)| i.lines.1 - i.lines.0);
            classes.push(match (owner, import) {
                (Some((i, _)), _) => LineClass::Def(i as u32),
                (None, Some((i, _))) => LineClass::Import(i as u32),
                (None, None) => LineClass::Top,
            });
        }
        self.line_class = classes;
    }

    /// The class of 1-based line `line`; lines past the end are inert.
    pub fn class_of(&self, line: usize) -> LineClass {
        self.line_class
            .get(line.wrapping_sub(1))
            .copied()
            .unwrap_or(LineClass::Inert)
    }

    /// Leaf definitions whose span contains 1-based `line`.
    ///
    /// A leaf contains no other definition that also contains the line.
    /// Two definitions on one line share a span, so both are leaves;
    /// [`Self::class_of`] keeps only the first. A nested definition is the
    /// only leaf of the lines inside it.
    pub fn defs_on_line(&self, line: usize) -> Vec<u32> {
        let hits: Vec<usize> = self
            .defs
            .iter()
            .enumerate()
            .filter(|(_, def)| def.lines.0 <= line && line <= def.lines.1)
            .map(|(index, _)| index)
            .collect();
        hits.iter()
            .copied()
            .filter(|&index| {
                let span = self.defs[index].lines;
                !hits.iter().any(|&other| {
                    let inner = self.defs[other].lines;
                    other != index && span.0 <= inner.0 && inner.1 <= span.1 && span != inner
                })
            })
            .map(|index| index as u32)
            .collect()
    }

    /// Definitions a change to `line` seeds.
    ///
    /// `classified` is what [`Self::class_of`] named. When that definition
    /// is a leaf on the line, every leaf is seeded: two definitions can
    /// share the line and `class_of` keeps one. An annotation comment is
    /// classified as the definition it speaks for even when that span does
    /// not contain the comment; seed that definition alone, not whatever
    /// outer span happens to contain the comment.
    pub fn seeded_defs(&self, line: usize, classified: u32) -> Vec<u32> {
        let on_line = self.defs_on_line(line);
        if on_line.contains(&classified) {
            on_line
        } else {
            vec![classified]
        }
    }
}

/// Stands for an interpolated part of a path literal.
pub const WILDCARD: char = '\0';

/// Whether a request path literal could be served by a route pattern.
///
/// Segments must agree one by one, where a pattern parameter (`:id`, `*rest`)
/// or an interpolated literal part matches anything. A literal that is
/// shorter than the pattern matches as a prefix, because tests often build a
/// path from a base (`base <> "/members"`); that needs two fixed segments,
/// so that `/` or `/api` does not match every route.
pub fn path_reaches(literal: &str, pattern: &str) -> bool {
    let segments = |path: &str| -> Vec<String> {
        path.split(['?', '#'])
            .next()
            .unwrap_or("")
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    let literal = segments(literal);
    let pattern = segments(pattern);
    let open = |segment: &str| segment.contains(WILDCARD);
    let glob = pattern.last().is_some_and(|s| s.starts_with('*'));
    if literal.len() > pattern.len() && !glob {
        // An interpolated tail may hold further segments.
        return false;
    }
    let agree = literal.iter().zip(&pattern).all(|(have, want)| {
        want.starts_with(':') || want.starts_with('*') || open(have) || have == want
    });
    if !agree {
        return false;
    }
    if literal.len() >= pattern.len() {
        return true;
    }
    literal.iter().filter(|s| !open(s)).count() >= 2
}

/// Where the walk currently records references: a definition or the top.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Owner {
    #[default]
    Top,
    Def(usize),
}

impl FileFacts {
    pub fn owner(&mut self, owner: Owner) -> &mut Def {
        match owner {
            Owner::Top => &mut self.top,
            Owner::Def(i) => &mut self.defs[i],
        }
    }

    pub fn push(&mut self, def: Def) -> Owner {
        self.defs.push(def);
        Owner::Def(self.defs.len() - 1)
    }
}

pub fn text<'a>(node: tree_sitter::Node, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

pub fn span(node: tree_sitter::Node) -> (usize, usize) {
    let end = node.end_position();
    // A node ending at column 0 stops on the previous line.
    let last = if end.column == 0 && end.row > node.start_position().row {
        end.row
    } else {
        end.row + 1
    };
    (node.start_position().row + 1, last)
}

pub fn children(node: tree_sitter::Node) -> Vec<tree_sitter::Node> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

/// The grammar a file of `family` at `path` is parsed with.
pub fn grammar(family: Family, path: &Path) -> tree_sitter::Language {
    match family {
        Family::Elixir => tree_sitter_elixir::LANGUAGE.into(),
        // The TSX grammar reads JavaScript and JSX; only `.ts` needs the
        // plain one, where `<T>value` is a cast rather than an element.
        Family::Js => match path.extension().and_then(|e| e.to_str()) {
            Some("ts" | "mts" | "cts") => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            _ => tree_sitter_typescript::LANGUAGE_TSX.into(),
        },
        Family::Go => tree_sitter_go::LANGUAGE.into(),
        Family::Python => tree_sitter_python::LANGUAGE.into(),
        Family::Rust => tree_sitter_rust::LANGUAGE.into(),
    }
}

/// Parse `source` with `language`; `None` if the parser gives up.
pub fn parse(language: tree_sitter::Language, source: &str) -> Option<tree_sitter::Tree> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).ok()?;
    parser.parse(source, None)
}

/// Serde for the fixed reason strings facts carry (`&'static str`). A
/// string read back is interned, so the set of leaked strings is the set of
/// distinct reasons, however many files are read.
mod static_str {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashSet;
    use std::sync::Mutex;

    static INTERNED: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);

    pub fn serialize<S: Serializer>(
        value: &Option<&'static str>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<&'static str>, D::Error> {
        let Some(text) = Option::<String>::deserialize(deserializer)? else {
            return Ok(None);
        };
        let mut guard = INTERNED.lock().unwrap_or_else(|e| e.into_inner());
        let set = guard.get_or_insert_with(HashSet::new);
        if let Some(known) = set.get(text.as_str()) {
            return Ok(Some(known));
        }
        let leaked: &'static str = Box::leak(text.into_boxed_str());
        set.insert(leaked);
        Ok(Some(leaked))
    }
}

#[cfg(test)]
mod tests {
    use super::{Def, DefKind, Family, FileFacts};

    #[test]
    fn defs_on_line_keeps_only_the_innermost() {
        let mut facts = FileFacts::new(Family::Js);
        facts.push(Def::new("outer", DefKind::Function, (1, 5)));
        facts.push(Def::new("inner", DefKind::Function, (3, 3)));
        facts.push(Def::new("beside", DefKind::Function, (3, 3)));
        // The outer span contains both one-line definitions. Those two
        // share a span, so neither contains the other.
        assert_eq!(facts.defs_on_line(3), vec![1, 2]);
        assert_eq!(facts.defs_on_line(2), vec![0]);
        assert!(facts.defs_on_line(6).is_empty());
        // The classified leaf stands for every sibling on the line.
        assert_eq!(facts.seeded_defs(3, 1), vec![1, 2]);
        // A comment classified as `inner` but sitting on a line only the
        // outer span contains stays `inner`.
        assert_eq!(facts.seeded_defs(2, 1), vec![1]);
        assert_eq!(facts.seeded_defs(6, 1), vec![1]);
    }
}
