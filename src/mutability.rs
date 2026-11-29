//! Read-only access capabilities and inferred heap mutation effects. This is a
//! source semantic pass: assignment still shares objects and bytecode is unchanged.
use crate::analysis::ClonePlan;
use crate::ast::*;
use crate::diagnostic::{Diagnostic, SourceSpan};
use crate::runtime::clone::CloneShape;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Read-only origins of results that may be any object, including one the
/// analyzed body allocated and passed or captured.
const INDIRECT_RESULT: &str = "indirect call result";
const NATIVE_RESULT: &str = "native call result";
const AWAIT_RESULT: &str = "await result";

/// Positions of one composed clone kept apart. A larger copy is a single
/// abstract object, which keeps summaries of deeply nested types small.
const MAX_DISTINCT_POSITIONS: usize = 32;

/// Derived `clone` methods analyzed in place, one inside another: the receiver
/// and its derived parts. Deeper parts use their summaries, which assume that
/// fields of one type may share containers.
const MAX_INLINED_DERIVES: usize = 2;

// Nested defaults recurse through checking and code generation.
const MAX_DEFAULT_DEPTH: usize = 64;
// An exit inside a cleanup repeats the older cleanups, so every further level
// at least doubles the generated code.
const MAX_CLEANUP_DEPTH: usize = 64;

pub(crate) fn expr_id(expr: &Expr) -> usize {
    expr.node() as *const Expr as usize
}
fn stmt_id(stmt: &Stmt) -> usize {
    stmt.node() as *const Stmt as usize
}
fn annotation_may_reference(ty: &TypeAnnotation) -> bool {
    matches!(
        &ty.kind,
        TypeKind::Bytes
            | TypeKind::Named(_)
            | TypeKind::ResolvedName { .. }
            | TypeKind::Applied { .. }
            | TypeKind::ResolvedApplied { .. }
            | TypeKind::TypeParameter(_)
            | TypeKind::SelfType
            | TypeKind::Array(_)
            | TypeKind::Tuple(_)
            | TypeKind::Function { .. }
    )
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueKind {
    Scalar,
    Reference,
    Never,
    Invalid,
}
#[derive(Default)]
pub(crate) struct Facts {
    pub values: HashMap<usize, ValueKind>,
    pub calls: HashMap<usize, String>,
    pub specializations: HashMap<usize, String>,
    pub mutating_calls: BTreeSet<usize>,
    pub structural_clones: BTreeSet<usize>,
    /// Clones that call `Clone` implementations or rebuild a struct.
    pub clone_plans: HashMap<usize, ClonePlan>,
    pub globals: HashMap<usize, String>,
    pub symbol_names: HashMap<String, String>,
    pub invalid_bindings: BTreeSet<usize>,
    pub fallback_possible: HashMap<usize, bool>,
    pub iterations: HashMap<usize, Vec<Option<crate::analysis::IterationMethods>>>,
    pub function_values: BTreeMap<String, crate::analysis::Type>,
    pub function_value_sites: HashMap<usize, String>,
    pub indirect_signatures: HashMap<usize, crate::analysis::Type>,
}

/// An expression and one position of its result. Most expressions have the one
/// position 0; a composed clone numbers its containers and `Clone` calls.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Site {
    expr: usize,
    position: usize,
}
impl Site {
    fn of(expr: &Expr) -> Self {
        Self {
            expr: expr_id(expr),
            position: 0,
        }
    }
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Root {
    Parameter(usize),
    Global(String),
    /// An allocation, and the call through which a summary delivered it.
    Fresh(Site, Site),
    Function(String),
}
impl Root {
    fn fresh(expr: usize) -> Self {
        Self::Fresh(Site { expr, position: 0 }, Site::default())
    }
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Field(String),
    Index(i64),
    AnyIndex,
    Descendant,
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Path {
    root: Root,
    keys: Vec<Key>,
}
impl Path {
    fn child(&self, key: Key) -> Self {
        let mut path = self.clone();
        // Recursive summaries have a finite abstract domain. Widen deep paths
        // to all descendants rather than dropping a read-only fact.
        if path.keys.last() != Some(&Key::Descendant) {
            path.keys.push(if path.keys.len() >= 4 {
                Key::Descendant
            } else {
                key
            });
        }
        path
    }
}
/// The references a value may stand for, sorted, with at most one entry for each
/// path in each of the writable and read-only classes. Calls and control flow
/// combine origins differently at nearly every step, so keeping each combination
/// apart grows exponentially. Checks only need the union of origins per class.
#[derive(Clone, Default, PartialEq, Eq)]
struct Access {
    refs: Vec<Reference>,
}
#[derive(Clone, PartialEq, Eq)]
struct Reference {
    path: Path,
    readonly: BTreeSet<String>,
    // Provenance also counts mutable uses through aliases of a local var.
    locals: BTreeSet<usize>,
    // Distinct origins share this entry, which therefore rules out a strong
    // update even when it is the only entry.
    merged: bool,
}
impl Reference {
    fn class(&self) -> (&Path, bool) {
        (&self.path, !self.readonly.is_empty())
    }
    fn merge(&mut self, other: &Self) {
        self.merged |= other.merged;
        if self.readonly != other.readonly || self.locals != other.locals {
            self.merged = true;
            for name in &other.readonly {
                if !self.readonly.contains(name) {
                    self.readonly.insert(name.clone());
                }
            }
            self.locals.extend(&other.locals);
        }
    }
}
impl Access {
    fn root(root: Root) -> Self {
        symbolic(Path { root, keys: vec![] })
    }
    fn slot(&self, reference: &Reference) -> Result<usize, usize> {
        self.refs
            .binary_search_by(|entry| entry.class().cmp(&reference.class()))
    }
    fn insert(&mut self, reference: Reference) {
        match self.slot(&reference) {
            Ok(index) => self.refs[index].merge(&reference),
            Err(index) => self.refs.insert(index, reference),
        }
    }
    fn union(&mut self, other: &Self) {
        if self.refs.is_empty() {
            self.refs.clone_from(&other.refs);
            return;
        }
        for reference in &other.refs {
            match self.slot(reference) {
                Ok(index) => self.refs[index].merge(reference),
                Err(index) => self.refs.insert(index, reference.clone()),
            }
        }
    }
    /// Unions `value` as observed through `through`, whose read-only origins
    /// and local provenance apply to every reference reached through it.
    fn union_through(&mut self, value: &Self, through: &Reference) {
        if through.readonly.is_empty() && through.locals.is_empty() {
            self.union(value);
            return;
        }
        for reference in &value.refs {
            let mut reference = reference.clone();
            reference.readonly.extend(through.readonly.iter().cloned());
            reference.locals.extend(&through.locals);
            reference.merged |= through.merged;
            self.insert(reference);
        }
    }
    fn map(&self, mut f: impl FnMut(&mut Reference)) -> Self {
        let mut result = Self::default();
        for reference in &self.refs {
            let mut reference = reference.clone();
            f(&mut reference);
            result.insert(reference);
        }
        result
    }
    fn readonly(&self, name: &str) -> Self {
        self.map(|r| {
            r.readonly.insert(name.into());
        })
    }
}
type Heap = BTreeMap<Path, Access>;
#[derive(Clone, PartialEq, Eq)]
struct Binding {
    mutable: bool,
    shared: bool,
    value: Access,
}
#[derive(Clone)]
struct Deferred<'a> {
    body: &'a Block,
    scopes: Vec<HashMap<String, usize>>,
}
#[derive(Clone)]
struct State<'a> {
    bindings: BTreeMap<usize, Binding>,
    scopes: Vec<HashMap<String, usize>>,
    globals: BTreeMap<String, Binding>,
    heap: Heap,
    allocations: BTreeSet<Root>,
    many: BTreeSet<Root>,
    deferred_roots: BTreeSet<Root>,
    defers: Vec<Deferred<'a>>,
    alive: bool,
}
impl Default for State<'_> {
    fn default() -> Self {
        Self {
            bindings: BTreeMap::new(),
            scopes: vec![HashMap::new()],
            globals: BTreeMap::new(),
            heap: BTreeMap::new(),
            allocations: BTreeSet::new(),
            many: BTreeSet::new(),
            deferred_roots: BTreeSet::new(),
            defers: vec![],
            alive: true,
        }
    }
}
impl State<'_> {
    fn join(&mut self, other: &Self) {
        self.allocations.extend(other.allocations.iter().cloned());
        self.many.extend(other.many.iter().cloned());
        self.deferred_roots
            .extend(other.deferred_roots.iter().cloned());
        for (id, b) in &other.bindings {
            self.bindings
                .entry(*id)
                .and_modify(|v| {
                    v.shared |= b.shared;
                    v.value.union(&b.value);
                })
                .or_insert_with(|| b.clone());
        }
        for (name, b) in &other.globals {
            self.globals
                .entry(name.clone())
                .and_modify(|v| v.value.union(&b.value))
                .or_insert_with(|| b.clone());
        }
        for (path, value) in &other.heap {
            // Missing symbolic cells are unknown, not empty. A branch which
            // does not replace a field retains its incoming alias capability.
            if !self.heap.contains_key(path) && !matches!(path.root, Root::Fresh(..)) {
                let old = symbolic(path.clone());
                self.heap.insert(path.clone(), old);
            }
            self.heap.entry(path.clone()).or_default().union(value);
        }
        for (path, value) in &mut self.heap {
            if !other.heap.contains_key(path) && !matches!(path.root, Root::Fresh(..)) {
                value.union(&symbolic(path.clone()));
            }
        }
    }
}
fn symbolic(path: Path) -> Access {
    Access {
        refs: vec![Reference {
            path,
            readonly: BTreeSet::new(),
            locals: BTreeSet::new(),
            merged: false,
        }],
    }
}
#[derive(Clone, Default, PartialEq, Eq)]
struct Summary {
    returns: bool,
    mutations: BTreeSet<Path>,
    returned: Access,
    heap: Heap,
    globals: BTreeMap<String, Access>,
    allocations: BTreeSet<Root>,
    many: BTreeSet<Root>,
    deferred_roots: BTreeSet<Root>,
}
impl Summary {
    fn join(&mut self, other: Self) {
        self.returns |= other.returns;
        self.mutations.extend(other.mutations);
        self.returned.union(&other.returned);
        self.allocations.extend(other.allocations);
        self.many.extend(other.many);
        self.deferred_roots.extend(other.deferred_roots);
        for (path, value) in other.heap {
            self.heap.entry(path).or_default().union(&value);
        }
        for (name, value) in other.globals {
            self.globals.entry(name).or_default().union(&value);
        }
    }
}
struct Local {
    name: String,
    span: Option<SourceSpan>,
    valid: bool,
}
impl Local {
    /// Source identity shared by a generic template and its instances.
    fn declaration(&self) -> Option<(String, usize, usize, String)> {
        let span = self.span.as_ref()?;
        Some((
            span.source.name.clone(),
            span.range.start,
            span.range.end,
            self.name.clone(),
        ))
    }
}
/// One composed clone being analyzed.
struct Copying<'p> {
    plan: &'p ClonePlan,
    /// The expression allocating the containers, and the call delivering them.
    origin: usize,
    site: Site,
    /// The last position numbered, in traversal order.
    position: usize,
    /// For each position, the position whose container stands for it.
    shared: Vec<usize>,
}
/// Numbers a position of a derived method analyzed for a position of an outer
/// copy; `outer` is 0 elsewhere. A collision only merges two abstract objects.
fn nested_position(outer: usize, position: usize) -> usize {
    outer.wrapping_mul(1009).wrapping_add(position)
}
/// Whether a part is copied by one `Clone` implementation, with no container.
fn contains_only_a_call(shape: &CloneShape) -> bool {
    match shape {
        CloneShape::Nullable(inner) => contains_only_a_call(inner),
        shape => matches!(shape, CloneShape::Leaf(_)),
    }
}
/// The containers and `Clone` calls of a copy that may hold references.
/// Containers of scalars alone are not counted.
fn position_count(shape: &CloneShape) -> usize {
    if !shape.is_composed() {
        return 0;
    }
    match shape {
        CloneShape::Scalar => 0,
        CloneShape::Nullable(inner) => position_count(inner),
        CloneShape::Leaf(_) => 1,
        CloneShape::Array(element) => 1 + position_count(element),
        CloneShape::Tuple(items) => 1 + items.iter().map(position_count).sum::<usize>(),
        CloneShape::Fields(fields) => {
            1 + fields
                .iter()
                .map(|(_, field)| position_count(field))
                .sum::<usize>()
        }
    }
}
/// Whether a reference comes from a result that may be any object.
fn may_be_any_object(reference: &Reference) -> bool {
    [INDIRECT_RESULT, NATIVE_RESULT, AWAIT_RESULT]
        .iter()
        .any(|origin| reference.readonly.contains(*origin))
}
/// The shape of a position's type, which nil does not change.
fn without_nil(shape: &CloneShape) -> CloneShape {
    match shape {
        CloneShape::Nullable(inner) => without_nil(inner),
        CloneShape::Array(element) => CloneShape::Array(Box::new(without_nil(element))),
        CloneShape::Tuple(items) => CloneShape::Tuple(items.iter().map(without_nil).collect()),
        CloneShape::Fields(fields) => CloneShape::Fields(
            fields
                .iter()
                .map(|(name, field)| (name.clone(), without_nil(field)))
                .collect(),
        ),
        CloneShape::Scalar | CloneShape::Leaf(_) => shape.clone(),
    }
}
/// An object a source of a composed clone may be.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Identity<'p> {
    /// What this path holds. An allocation made here is its own empty path.
    Path(&'p Path),
    /// Any object this body did not see being allocated.
    External,
    /// A value the analysis does not track.
    Untracked,
}
struct Loop<'a> {
    cleanup: usize,
    breaks: Vec<State<'a>>,
    continues: Vec<State<'a>>,
}
enum Iteration<'a> {
    Custom {
        iterable: &'a Expr,
        pattern: &'a BindingPattern,
        methods: crate::analysis::IterationMethods,
        iterator: Access,
    },
    Sequence {
        pattern: &'a BindingPattern,
        collection: Access,
    },
}
/// Declarations every pass reads. A pass borrows them: copying them per function
/// made checking quadratic in the number of declarations.
struct Declarations<'a> {
    functions: HashMap<String, &'a FunctionDecl>,
    constructors: HashMap<String, &'a [StructField]>,
    globals: Vec<&'a Item>,
    generic_mutating_targets: HashMap<String, BTreeSet<String>>,
}
struct Pass<'a> {
    facts: &'a Facts,
    declarations: &'a Declarations<'a>,
    summaries: &'a BTreeMap<String, Summary>,
    state: State<'a>,
    summary: Summary,
    locals: BTreeMap<usize, Local>,
    mutated: BTreeSet<usize>,
    attempted: BTreeSet<usize>,
    loops: Vec<Loop<'a>>,
    diagnostics: Vec<Diagnostic>,
    emit: bool,
    location: Option<SourceSpan>,
    persistent: BTreeSet<Root>,
    /// Roots for objects a closure body may reach under two names: its
    /// parameters, and while analyzing it, what it captured.
    opaque: BTreeSet<Root>,
    observations: Vec<State<'a>>,
    generic_mutating_methods: HashMap<String, BTreeSet<String>>,
    generic_template: bool,
    /// Derived `clone` methods currently analyzed in place of their summaries.
    inlined_derives: Vec<String>,
    // Summaries read by this pass, used to skip unchanged fixed-point work.
    dependencies: BTreeSet<String>,
    // Defaults being expanded into the current call, and all expansions so far.
    expanding: Vec<usize>,
    expansions: usize,
    // Cleanups being analyzed inside each other, and all of them so far.
    cleanup_depth: usize,
    cleanups: usize,
    cleanup_limited: bool,
}

pub(crate) fn check(program: &Program, facts: &Facts) -> Vec<Diagnostic> {
    let generic_mutating_targets = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Extend(extension) if !extension.type_params.is_empty() => {
                let methods = extension
                    .methods
                    .iter()
                    .filter(|method| method.mutating_receiver)
                    .map(|method| method.name.clone())
                    .collect::<BTreeSet<_>>();
                (!methods.is_empty()).then(|| (extension.target.canonical(), methods))
            }
            _ => None,
        })
        .collect::<HashMap<_, _>>();
    let functions: HashMap<_, _> = program
        .items
        .iter()
        .flat_map(|item| match item {
            Item::Function(function) => vec![(function.name.clone(), function)],
            Item::Extend(extension) => extension
                .methods
                .iter()
                .map(|method| (method.function.name.clone(), &method.function))
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    let mut constructors = HashMap::new();
    for item in &program.items {
        match item {
            Item::StructDecl { name, fields, .. } => {
                constructors.insert(name.clone(), fields.as_slice());
            }
            Item::EnumDecl { name, variants, .. } => {
                for v in variants {
                    constructors.insert(format!("{name}::{}", v.name), v.payload.as_slice());
                }
            }
            _ => {}
        }
    }
    let mut summaries: BTreeMap<_, _> = functions
        .keys()
        .map(|name| (name.clone(), Summary::default()))
        .collect();
    let declarations = Declarations {
        functions,
        constructors,
        globals: program
            .items
            .iter()
            .filter(|item| matches!(item, Item::GlobalConst { .. } | Item::GlobalVar { .. }))
            .collect(),
        generic_mutating_targets,
    };
    let functions = &declarations.functions;
    // Monotone fixed point, including mutually recursive helpers. Effects are
    // compiler data, not mandatory source annotations or runtime string lookup.
    // A pass is a deterministic function of the summaries it reads. A function
    // whose dependencies did not change would recompute the summary already
    // joined into its entry, so only functions reading changed summaries rerun.
    // Each round reads the previous round's summaries and touches only the
    // functions it reruns, so a long call chain does not cost a whole-program
    // sweep or copy per link.
    let mut readers: HashMap<String, BTreeSet<&str>> = HashMap::new();
    let mut pending: BTreeSet<&str> = functions.keys().map(String::as_str).collect();
    while !pending.is_empty() {
        let mut updates = Vec::new();
        for name in pending {
            let mut p = Pass::new(facts, &declarations, &summaries, false);
            p.globals();
            p.function(functions[name]);
            for read in p.dependencies {
                readers.entry(read).or_default().insert(name);
            }
            let mut joined = summaries[name].clone();
            joined.join(p.summary);
            if joined != summaries[name] {
                updates.push((name, joined));
            }
        }
        pending = BTreeSet::new();
        for (name, summary) in updates {
            if let Some(read_by) = readers.get(name) {
                pending.extend(read_by);
            }
            summaries.insert(name.to_owned(), summary);
        }
    }
    let mut all_locals = BTreeMap::new();
    let mut mutated = BTreeSet::new();
    let mut attempted = BTreeSet::new();
    // Source declarations of local `var`s which some analysis found necessary.
    let mut justified = BTreeSet::new();
    let mut diagnostics = vec![];
    for function in functions.values() {
        // Generic templates need concrete type-checker facts before their
        // method effects are validated. Their summaries still participate in
        // interprocedural analysis, but diagnostics are emitted for concrete
        // declarations after their effects can be resolved.
        let template = !function.type_params.is_empty();
        let mut p = Pass::new(facts, &declarations, &summaries, !template);
        p.globals();
        p.function(function);
        if template {
            // A template treats every type-parameter value as a possible
            // reference. A `var` it needs must stay valid in instances where
            // the value is a scalar, because all of them share one source.
            justified.extend(
                p.locals
                    .iter()
                    .filter(|(id, _)| p.mutated.contains(id) || p.attempted.contains(id))
                    .filter_map(|(_, local)| local.declaration()),
            );
            continue;
        }
        diagnostics.extend(p.diagnostics);
        all_locals.extend(p.locals);
        mutated.extend(p.mutated);
        attempted.extend(p.attempted);
    }
    // Also check defaults never used by a call and global initializer effects.
    let mut p = Pass::new(facts, &declarations, &summaries, true);
    p.globals();
    for fields in declarations
        .constructors
        .values()
        .copied()
        .chain(functions.values().map(|f| f.params.as_slice()))
    {
        for field in fields {
            if let Some(expr) = &field.default {
                p.default_value(expr);
                p.state.alive = true;
            }
        }
    }
    diagnostics.extend(p.diagnostics);
    // One instance needing a `var` is enough for the declaration they share.
    justified.extend(
        all_locals
            .iter()
            .filter(|(id, _)| mutated.contains(id) || attempted.contains(id))
            .filter_map(|(_, local)| local.declaration()),
    );
    for (id, local) in &all_locals {
        if local.valid
            && !mutated.contains(id)
            && !attempted.contains(id)
            && local
                .declaration()
                .is_none_or(|declaration| !justified.contains(&declaration))
        {
            diagnostics.push(Diagnostic::new(
                "E1006",
                format!(
                    "local var `{}` requires a reachable mutation; use const",
                    local.name
                ),
                local.span.clone(),
            ));
        }
    }
    diagnostics.sort_by_key(|d| {
        (
            d.span
                .as_ref()
                .map(|s| (s.source.name.clone(), s.range.start)),
            d.code,
            d.message.clone(),
        )
    });
    diagnostics.dedup();
    diagnostics
}

impl<'a> Pass<'a> {
    fn new(
        facts: &'a Facts,
        declarations: &'a Declarations<'a>,
        summaries: &'a BTreeMap<String, Summary>,
        emit: bool,
    ) -> Self {
        Self {
            facts,
            declarations,
            summaries,
            state: State::default(),
            summary: Summary::default(),
            locals: BTreeMap::new(),
            mutated: BTreeSet::new(),
            attempted: BTreeSet::new(),
            loops: vec![],
            diagnostics: vec![],
            emit,
            location: None,
            persistent: BTreeSet::new(),
            opaque: BTreeSet::new(),
            observations: vec![],
            generic_mutating_methods: HashMap::new(),
            generic_template: false,
            inlined_derives: Vec::new(),
            dependencies: BTreeSet::new(),
            expanding: Vec::new(),
            expansions: 0,
            cleanup_depth: 0,
            cleanups: 0,
            cleanup_limited: false,
        }
    }
    /// Analyzes a default at a call which omits it. Defaults expand in place, so
    /// this is the first phase to meet a default that has no finite expansion;
    /// its diagnostic stops compilation before code generation repeats it.
    fn default_value(&mut self, default: &'a Expr) -> Access {
        let id = expr_id(default);
        self.expansions = self.expansions.saturating_add(1);
        let error = if self.expanding.contains(&id) {
            Some("default value expands itself recursively")
        } else if self.expanding.len() >= MAX_DEFAULT_DEPTH {
            Some("default value expansion depth limit exceeded")
        } else if self.expansions > crate::bytecode::LIMIT {
            // Every expansion emits at least one instruction.
            Some("default value expansion work limit exceeded")
        } else {
            None
        };
        if let Some(message) = error {
            if self.emit {
                self.diagnostics.push(Diagnostic::new(
                    "E4003",
                    message,
                    default.span().cloned().or_else(|| self.location.clone()),
                ));
            }
            return Access::default();
        }
        self.expanding.push(id);
        let scopes = std::mem::replace(&mut self.state.scopes, vec![HashMap::new()]);
        let value = self.expr(default);
        self.state.scopes = scopes;
        self.expanding.pop();
        value
    }
    fn summary_for(&mut self, name: &str) -> Option<&'a Summary> {
        let summary = self.summaries.get(name);
        if summary.is_some() {
            self.dependencies.insert(name.to_owned());
        }
        summary
    }
    fn kind(&self, expr: &Expr) -> ValueKind {
        self.facts
            .values
            .get(&expr_id(expr))
            .copied()
            .unwrap_or(ValueKind::Reference)
    }
    fn define(&mut self, name: &str, id: usize, mutable: bool, value: Access) {
        self.state.bindings.insert(
            id,
            Binding {
                mutable,
                shared: false,
                value,
            },
        );
        self.state
            .scopes
            .last_mut()
            .unwrap()
            .insert(name.into(), id);
    }
    fn define_pattern(&mut self, pattern: &BindingPattern, value: Access, mutable: bool) {
        match pattern {
            BindingPattern::Name(name) => {
                self.define(name, name.as_ptr() as usize, mutable, value);
            }
            BindingPattern::Tuple(items) => {
                for (index, item) in items.iter().enumerate() {
                    let projected = self.project(&value, &Key::Index(index as i64));
                    self.define_pattern(item, projected, mutable);
                }
            }
        }
    }
    fn local_id(&self, name: &str) -> Option<usize> {
        self.state
            .scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name).copied())
    }
    fn globals(&mut self) {
        let declarations = self.declarations;
        for item in &declarations.globals {
            if let Item::GlobalConst { name, .. } | Item::GlobalVar { name, .. } = item {
                self.state.globals.insert(
                    name.clone(),
                    Binding {
                        mutable: matches!(item, Item::GlobalVar { .. }),
                        shared: false,
                        value: Access::root(Root::Global(name.clone())),
                    },
                );
            }
        }
        for item in &declarations.globals {
            if let Item::GlobalConst { name, value, .. } | Item::GlobalVar { name, value, .. } =
                item
            {
                let access = self.expr(value);
                self.state.globals.get_mut(name).unwrap().value = access;
                self.state.alive = true;
            }
        }
        // Initialization is validated but is not part of a function's effects.
        self.persistent.extend(
            self.state
                .globals
                .values()
                .flat_map(|b| b.value.refs.iter().map(|r| r.path.root.clone())),
        );
        self.persistent
            .extend(self.state.heap.keys().map(|p| p.root.clone()));
        self.summary = Summary::default();
    }
    fn function(&mut self, f: &'a FunctionDecl) {
        self.generic_template = !f.type_params.is_empty();
        self.generic_mutating_methods.clear();
        if self.generic_template {
            for parameter in &f.params {
                let Some(ty) = &parameter.ty else {
                    continue;
                };
                if let Some(methods) = self
                    .declarations
                    .generic_mutating_targets
                    .get(&ty.canonical())
                {
                    self.generic_mutating_methods
                        .insert(parameter.name.clone(), methods.clone());
                }
            }
        }
        self.state.scopes.push(HashMap::new());
        for (index, param) in f.params.iter().enumerate() {
            let value = if param.ty.as_ref().is_none_or(annotation_may_reference) {
                Access::root(Root::Parameter(index))
            } else {
                Access::default()
            };
            self.define(&param.name, param as *const Param as usize, true, value);
        }
        let value = self.block(&f.body);
        if self.state.alive {
            self.summary.returned.union(&value);
            self.summary.returns = true;
            self.save_heap();
        }
        // Heap cells are templates for reference-containing returned objects and
        // stores through parameters. Local identity never becomes an ABI feature.
    }
    fn save_heap(&mut self) {
        self.summary.many.extend(self.state.many.iter().cloned());
        self.summary
            .deferred_roots
            .extend(self.state.deferred_roots.iter().cloned());
        for (path, access) in &self.state.heap {
            self.summary
                .heap
                .entry(path.clone())
                .or_default()
                .union(access);
        }
    }
    fn read(&self, expr: &Expr, name: &str) -> Access {
        if let Some(id) = self.local_id(name) {
            let b = &self.state.bindings[&id];
            let value = if b.mutable {
                b.value.clone()
            } else {
                b.value.readonly(name)
            };
            if self.locals.contains_key(&id) && b.mutable {
                value.map(|r| {
                    r.locals.insert(id);
                })
            } else {
                value
            }
        } else {
            let name = self
                .facts
                .globals
                .get(&expr_id(expr))
                .map_or(name, String::as_str);
            self.state
                .globals
                .get(name)
                .map_or_else(Access::default, |b| {
                    let mut value = b.value.clone();
                    // Keep the binding origin in effects even if the initializer is
                    // fresh: another function can reassign this global before use.
                    value.union(&Access::root(Root::Global(name.into())));
                    if b.mutable {
                        value
                    } else {
                        value.readonly(name)
                    }
                })
        }
    }
    /// Heap cells sharing `root`, in heap order. Paths order by root first.
    fn cells(&self, root: &Root) -> impl Iterator<Item = (&Path, &Access)> {
        let start = Path {
            root: root.clone(),
            keys: vec![],
        };
        self.state
            .heap
            .range(start..)
            .take_while(move |(path, _)| &path.root == root)
    }
    /// Value of `parent.key`, before applying the capabilities of the
    /// reference through which `parent` was reached.
    fn child_value(&self, parent: &Path, key: &Key) -> Access {
        let child = parent.child(key.clone());
        let mut value = self
            .state
            .heap
            .get(&child)
            .cloned()
            .unwrap_or_else(|| symbolic(child.clone()));
        for (path, stored) in self.cells(&child.root) {
            let same_parent = path.keys.len() == child.keys.len()
                && path.keys[..path.keys.len().saturating_sub(1)]
                    == child.keys[..child.keys.len().saturating_sub(1)];
            if same_parent
                && (key == &Key::AnyIndex || path.keys.last() == Some(&Key::AnyIndex))
                && !matches!(path.keys.last(), Some(Key::Field(_)))
            {
                value.union(stored);
            }
            if path.keys.last() == Some(&Key::Descendant)
                && child.keys.starts_with(&path.keys[..path.keys.len() - 1])
            {
                value.union(stored);
            }
        }
        value
    }
    fn project(&self, access: &Access, key: &Key) -> Access {
        if key == &Key::Descendant {
            let mut result = access.clone();
            let mut pending = access.refs.clone();
            let mut visited = BTreeSet::new();
            while let Some(reference) = pending.pop() {
                if !visited.insert(reference.path.clone()) {
                    continue;
                }
                for (path, value) in self.cells(&reference.path.root) {
                    if path.keys.starts_with(&reference.path.keys) {
                        let value = value.map(|r| {
                            r.readonly.extend(reference.readonly.iter().cloned());
                            r.locals.extend(&reference.locals);
                        });
                        pending.extend(value.refs.iter().cloned());
                        result.union(&value);
                    }
                }
            }
            return result;
        }
        let mut result = Access::default();
        // References are ordered by path first, so capability variants of one
        // path are adjacent and share the same heap lookup.
        let mut cached: Option<(&Path, Access)> = None;
        for reference in &access.refs {
            if cached
                .as_ref()
                .is_none_or(|(path, _)| *path != &reference.path)
            {
                cached = Some((&reference.path, self.child_value(&reference.path, key)));
            }
            if let Some((_, value)) = &cached {
                result.union_through(value, reference);
            }
        }
        result
    }
    fn retain_deferred_store(&mut self, access: &Access, value: &Access) {
        if access
            .refs
            .iter()
            .any(|reference| self.state.deferred_roots.contains(&reference.path.root))
        {
            let reachable = self.project(value, &Key::Descendant);
            if self.emit
                && self.state.alive
                && reachable.refs.iter().any(|reference| {
                    !matches!(reference.path.root, Root::Function(_))
                        && !reference.readonly.is_empty()
                })
            {
                self.diagnostics.push(Diagnostic::new(
                    "E1003",
                    "cannot store const/read-only access into an object with deferred mutations",
                    self.location.clone(),
                ));
            }
            self.state.deferred_roots.extend(
                reachable
                    .refs
                    .into_iter()
                    .map(|reference| reference.path.root),
            );
        }
    }
    fn defer_mutations(&mut self, access: &Access) {
        let roots = self
            .project(access, &Key::Descendant)
            .refs
            .into_iter()
            .map(|reference| reference.path.root)
            .collect::<BTreeSet<_>>();
        self.state.many.extend(roots.iter().cloned());
        self.state.deferred_roots.extend(roots);
    }
    fn store(&mut self, access: &Access, key: Key, value: Access, strong: bool) {
        self.retain_deferred_store(access, &value);
        let strong = strong
            && matches!(access.refs.as_slice(), [reference] if !reference.merged)
            && !matches!(key, Key::AnyIndex | Key::Descendant);
        for reference in &access.refs {
            let path = reference.path.child(key.clone());
            if strong && !self.state.many.contains(&reference.path.root) {
                self.state.heap.insert(path, value.clone());
            } else {
                self.state.heap.entry(path).or_default().union(&value);
            }
        }
    }
    fn allocate(&mut self, root: Root) -> Access {
        if !self.state.allocations.insert(root.clone()) {
            self.state.many.insert(root.clone());
        }
        if self.state.alive {
            self.summary.allocations.insert(root.clone());
        }
        Access::root(root)
    }
    fn mutate(&mut self, access: &Access, expr: &Expr) {
        if self.kind(expr) == ValueKind::Invalid {
            return;
        }
        let readonly: BTreeSet<_> = access
            .refs
            .iter()
            .filter(|r| !matches!(r.path.root, Root::Function(_)))
            .flat_map(|r| r.readonly.iter().cloned())
            .collect();
        if !readonly.is_empty() && self.emit {
            self.diagnostics.push(Diagnostic::new(
                "E1003",
                format!(
                    "cannot mutate through const/read-only access from `{}`",
                    // `$` names are desugaring temporaries, such as the value
                    // of `if const`; the source binding is listed beside them.
                    readonly
                        .into_iter()
                        .filter(|name| !name.starts_with('$'))
                        .collect::<Vec<_>>()
                        .join("`, `")
                ),
                expr.span().cloned().or_else(|| self.location.clone()),
            ));
        }
        if self.state.alive {
            for r in &access.refs {
                if matches!(r.path.root, Root::Function(_)) {
                    continue;
                }
                self.attempted.extend(&r.locals);
                if r.readonly.is_empty() {
                    self.mutated.extend(&r.locals);
                    self.summary.mutations.insert(r.path.clone());
                }
            }
        }
    }
    fn cleanup(&mut self, from: usize) {
        while self.state.defers.len() > from {
            let deferred = self.state.defers.pop().unwrap();
            if !self.enter_cleanup(deferred.body) {
                continue;
            }
            let scopes = std::mem::replace(&mut self.state.scopes, deferred.scopes);
            let loops = std::mem::take(&mut self.loops);
            self.block(deferred.body);
            self.loops = loops;
            self.state.scopes = scopes;
            self.cleanup_depth -= 1;
        }
    }
    /// Exits run pending cleanups in place, here and in generated code. This
    /// phase meets the paths first, so it stops an expansion that cannot be
    /// compiled instead of following it.
    fn enter_cleanup(&mut self, body: &Block) -> bool {
        if self.cleanup_limited {
            return false;
        }
        self.cleanups = self.cleanups.saturating_add(1);
        if self.cleanup_depth < MAX_CLEANUP_DEPTH && self.cleanups <= crate::bytecode::LIMIT {
            self.cleanup_depth += 1;
            return true;
        }
        self.cleanup_limited = true;
        if self.emit {
            self.diagnostics.push(Diagnostic::new(
                "E4003",
                "deferred cleanup expansion limit exceeded",
                body.stmts
                    .first()
                    .and_then(Stmt::span)
                    .or_else(|| body.tail.as_deref().and_then(Expr::span))
                    .cloned()
                    .or_else(|| self.location.clone()),
            ));
        }
        false
    }
    fn block(&mut self, block: &'a Block) -> Access {
        let base = self.state.defers.len();
        self.state.scopes.push(HashMap::new());
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
        let value = block
            .tail
            .as_ref()
            .map_or_else(Access::default, |e| self.expr(e));
        if self.state.alive {
            self.cleanup(base);
        }
        self.state.defers.truncate(base);
        self.state.scopes.pop();
        value
    }
    fn stmt(&mut self, stmt: &'a Stmt) {
        let location = self.location.clone();
        self.location = stmt.span().cloned().or(location.clone());
        match stmt.node() {
            Stmt::VarDecl { pattern, value, .. } | Stmt::Const { pattern, value, .. } => {
                let reachable = self.state.alive;
                let access = self.expr(value);
                let id = stmt_id(stmt);
                let mutable = matches!(stmt.node(), Stmt::VarDecl { .. });
                let valid = self.kind(value) != ValueKind::Invalid
                    && !self.facts.invalid_bindings.contains(&id);
                if mutable && reachable {
                    match pattern {
                        BindingPattern::Name(name) => {
                            self.locals.insert(
                                id,
                                Local {
                                    name: name.clone(),
                                    span: stmt.span().cloned(),
                                    valid,
                                },
                            );
                        }
                        BindingPattern::Tuple(_) => {
                            pattern.visit_names(&mut |name| {
                                self.locals.insert(
                                    name.as_ptr() as usize,
                                    Local {
                                        name: name.to_owned(),
                                        span: stmt.span().cloned(),
                                        valid,
                                    },
                                );
                            });
                        }
                    }
                }
                if let BindingPattern::Name(name) = pattern {
                    self.define(name, id, mutable, access);
                } else {
                    self.define_pattern(pattern, access, mutable);
                }
            }
            Stmt::Comptime { name, value, .. } => {
                let access = self.expr(value);
                self.define(name, stmt_id(stmt), false, access);
            }
            Stmt::Assign { target, value } | Stmt::CompoundAssign { target, value, .. } => {
                let compound = matches!(stmt.node(), Stmt::CompoundAssign { .. });
                match target.node() {
                    Expr::Ident(name) => {
                        let left = self.read(target, name);
                        let right = self.expr(value);
                        let access = self.compound_value(stmt, left, right);
                        if let Some(id) = self.local_id(name) {
                            if self.state.alive && self.state.bindings[&id].mutable {
                                self.attempted.insert(id);
                            }
                            if self.state.bindings[&id].mutable
                                && self.kind(value) != ValueKind::Invalid
                            {
                                if self.state.bindings[&id].shared {
                                    let reachable = self.project(&access, &Key::Descendant);
                                    if reachable.refs.iter().any(|reference| {
                                        !matches!(reference.path.root, Root::Function(_))
                                            && !reference.readonly.is_empty()
                                    }) && self.emit
                                    {
                                        self.diagnostics.push(Diagnostic::new(
                                            "E1003",
                                            format!("cannot assign const/read-only access to mutable capture `{name}`"),
                                            value.span().cloned().or_else(|| self.location.clone()),
                                        ));
                                    }
                                }
                                if self.state.alive {
                                    self.mutated.insert(id);
                                }
                                self.state.bindings.get_mut(&id).unwrap().value = access;
                            }
                        } else {
                            let name = self
                                .facts
                                .globals
                                .get(&expr_id(target))
                                .unwrap_or(name)
                                .clone();
                            if self.state.alive
                                && self.state.globals.get(&name).is_some_and(|b| b.mutable)
                            {
                                self.retain_deferred_store(
                                    &Access::root(Root::Global(name.clone())),
                                    &access,
                                );
                                let deferred = self
                                    .state
                                    .deferred_roots
                                    .contains(&Root::Global(name.clone()));
                                let binding = self.state.globals.get_mut(&name).unwrap();
                                if deferred {
                                    binding.value.union(&access);
                                } else {
                                    binding.value = access.clone();
                                }
                                self.summary.globals.entry(name).or_default().union(&access);
                            }
                        }
                    }
                    Expr::Index(receiver, index) => {
                        let parent = self.expr(receiver);
                        self.expr(index);
                        let left = self.project(&parent, &index_key(index));
                        let right = self.expr(value);
                        let access = self.compound_value(stmt, left, right);
                        self.mutate(&parent, receiver);
                        self.store(&parent, index_key(index), access, !compound);
                    }
                    _ => {
                        self.expr(target);
                        self.expr(value);
                    }
                }
            }
            Stmt::Return(value) => {
                let value = value
                    .as_ref()
                    .map_or_else(Access::default, |e| self.expr(e));
                if self.state.alive {
                    self.summary.returned.union(&value);
                    self.summary.returns = true;
                    self.cleanup(0);
                    self.save_heap();
                }
                self.state.alive = false;
            }
            Stmt::Expr(expr) => {
                self.expr(expr);
            }
            Stmt::Crash { value, .. } => {
                self.expr(value);
                self.state.alive = false;
            }
            Stmt::Defer { body } => {
                // Check even dead code, but count effects at actual lexical exits,
                // with current alias capabilities rather than registration values.
                let saved = self.state.clone();
                self.state.alive = false;
                self.block(body);
                self.state = saved;
                if self.state.alive {
                    self.state.defers.push(Deferred {
                        body,
                        scopes: self.state.scopes.clone(),
                    });
                }
            }
            Stmt::Try {
                body,
                catch_name,
                catch_block,
            } => {
                self.try_blocks(body, catch_name, catch_block);
            }
            Stmt::If {
                cond,
                then_block,
                else_block,
            } => {
                self.expr(cond);
                self.branches(
                    bool_literal(cond),
                    |p| p.block(then_block),
                    |p| {
                        else_block
                            .as_ref()
                            .map_or_else(Access::default, |b| p.block(b))
                    },
                );
            }
            Stmt::When {
                name,
                value,
                then_block,
                else_block,
            } => {
                let access = self.expr(value);
                self.branches(
                    None,
                    |p| {
                        p.state.scopes.push(HashMap::new());
                        p.define(name, stmt_id(stmt), true, access);
                        let result = p.block(then_block);
                        p.state.scopes.pop();
                        result
                    },
                    |p| {
                        else_block
                            .as_ref()
                            .map_or_else(Access::default, |b| p.block(b))
                    },
                );
            }
            Stmt::While { cond, body } => {
                self.loop_body(Some(cond), body, None, &[]);
            }
            Stmt::For {
                var,
                start,
                end,
                step,
                body,
            } => {
                self.expr(start);
                self.expr(end);
                if let Some(e) = step {
                    self.expr(e);
                }
                self.state.scopes.push(HashMap::new());
                self.define(var, stmt_id(stmt), true, Access::default());
                self.loop_body(None, body, range_empty(start, end, step.as_deref()), &[]);
                self.state.scopes.pop();
            }
            Stmt::ForEach {
                pattern,
                iterable,
                body,
            } => {
                let collection = self.expr(iterable);
                let methods = self
                    .facts
                    .iterations
                    .get(&stmt_id(stmt))
                    .and_then(|methods| methods.first())
                    .cloned()
                    .flatten();
                let iteration = if let Some(methods) = methods {
                    let iterator = self.iteration_call(
                        iterable,
                        &methods.into_iter,
                        &methods.into_iter_template,
                        &collection,
                    );
                    Iteration::Custom {
                        iterable,
                        pattern,
                        methods,
                        iterator,
                    }
                } else {
                    Iteration::Sequence {
                        pattern,
                        collection,
                    }
                };
                self.state.scopes.push(HashMap::new());
                self.define_pattern(pattern, Access::default(), true);
                self.loop_body(None, body, None, &[iteration]);
                self.state.scopes.pop();
            }
            Stmt::ForZip { clauses, body } => {
                let mut empty = Some(false);
                let mut bindings = Vec::with_capacity(clauses.len());
                let mut iterations = Vec::new();
                let methods = self.facts.iterations.get(&stmt_id(stmt)).cloned();
                for (index, clause) in clauses.iter().enumerate() {
                    match clause {
                        ForClause::Range {
                            start, end, step, ..
                        } => {
                            self.expr(start);
                            self.expr(end);
                            if let Some(step) = step {
                                self.expr(step);
                            }
                            empty = match (empty, range_empty(start, end, step.as_deref())) {
                                (Some(true), _) | (_, Some(true)) => Some(true),
                                (Some(false), Some(false)) => Some(false),
                                _ => None,
                            };
                            bindings.push((clause, Access::default()));
                        }
                        ForClause::Each { pattern, iterable } => {
                            let collection = self.expr(iterable);
                            if empty != Some(true) {
                                empty = None;
                            }
                            let methods = methods
                                .as_ref()
                                .and_then(|methods| methods.get(index))
                                .cloned()
                                .flatten();
                            if let Some(methods) = methods {
                                let iterator = self.iteration_call(
                                    iterable,
                                    &methods.into_iter,
                                    &methods.into_iter_template,
                                    &collection,
                                );
                                if empty != Some(true) {
                                    iterations.push(Iteration::Custom {
                                        iterable,
                                        pattern,
                                        methods,
                                        iterator,
                                    });
                                }
                            } else if empty != Some(true) {
                                iterations.push(Iteration::Sequence {
                                    pattern,
                                    collection,
                                });
                            }
                            bindings.push((clause, Access::default()));
                        }
                    }
                }
                self.state.scopes.push(HashMap::new());
                for (clause, value) in bindings {
                    match clause {
                        ForClause::Range { var, .. } => {
                            self.define(var, clause as *const ForClause as usize, true, value);
                        }
                        ForClause::Each { pattern, .. } => {
                            self.define_pattern(pattern, value, true);
                        }
                    }
                }
                self.loop_body(None, body, empty, &iterations);
                self.state.scopes.pop();
            }
            Stmt::Break => {
                if self.state.alive && !self.loops.is_empty() {
                    let base = self.loops.last().unwrap().cleanup;
                    self.cleanup(base);
                    let state = self.state.clone();
                    self.loops.last_mut().unwrap().breaks.push(state);
                }
                self.state.alive = false;
            }
            Stmt::Continue => {
                if self.state.alive && !self.loops.is_empty() {
                    let base = self.loops.last().unwrap().cleanup;
                    self.cleanup(base);
                    let state = self.state.clone();
                    self.loops.last_mut().unwrap().continues.push(state);
                }
                self.state.alive = false;
            }
            Stmt::Invalid { binding } => {
                if let Some(name) = binding {
                    self.define(name, stmt_id(stmt), true, Access::default());
                }
            }
            Stmt::Use { .. } => {}
            Stmt::Located(..) => unreachable!("node() removes source-location wrappers"),
        }
        self.location = location;
        self.observe();
    }
    fn observe(&mut self) {
        if self.state.alive {
            for entry in &mut self.observations {
                entry.join(&self.state);
            }
        }
    }
    fn compound_value(&mut self, stmt: &Stmt, left: Access, right: Access) -> Access {
        if matches!(stmt.node(), Stmt::CompoundAssign { op: BinOp::Add, .. })
            && (!left.refs.is_empty() || !right.refs.is_empty())
        {
            let result = self.allocate(Root::fresh(stmt_id(stmt)));
            let mut children = self.project(&left, &Key::AnyIndex);
            children.union(&self.project(&right, &Key::AnyIndex));
            self.store(&result, Key::AnyIndex, children, false);
            result
        } else {
            right
        }
    }
    fn branches(
        &mut self,
        known: Option<bool>,
        then: impl FnOnce(&mut Self) -> Access,
        otherwise: impl FnOnce(&mut Self) -> Access,
    ) -> Access {
        let initial = self.state.clone();
        self.state.alive &= known != Some(false);
        let a = then(self);
        let first = self.state.clone();
        self.state = initial.clone();
        self.state.alive &= known != Some(true);
        let b = otherwise(self);
        let second = self.state.clone();
        let mut result = Access::default();
        if first.alive {
            result.union(&a);
        }
        if second.alive {
            result.union(&b);
        }
        self.state = if first.alive {
            first.clone()
        } else {
            second.clone()
        };
        if first.alive && second.alive {
            self.state.join(&second);
        }
        if !first.alive && !second.alive {
            self.state = initial;
            self.state.alive = false;
            self.state.join(&first);
            self.state.join(&second);
        }
        result
    }
    fn try_blocks(&mut self, body: &'a Block, name: &str, catch: &'a Block) -> Access {
        let initial = self.state.clone();
        self.observations.push(initial.clone());
        let success = self.block(body);
        let normal = self.state.clone();
        self.state = self.observations.pop().unwrap();
        self.state.scopes.push(HashMap::new());
        self.define(
            name,
            catch as *const Block as usize,
            false,
            Access::default(),
        );
        let failure = self.block(catch);
        self.state.scopes.pop();
        let exceptional = self.state.clone();
        if normal.alive {
            self.state = normal;
            if exceptional.alive {
                self.state.join(&exceptional);
            }
        }
        let mut value = success;
        if exceptional.alive {
            value.union(&failure);
        }
        value
    }
    fn iteration_call(
        &mut self,
        site: &'a Expr,
        name: &str,
        template: &str,
        receiver: &Access,
    ) -> Access {
        let name = if self.summaries.contains_key(name) {
            name
        } else {
            template
        };
        let result = if let Some(summary) = self.summary_for(name) {
            self.apply_call_summary(site, name, summary, std::slice::from_ref(receiver))
        } else {
            if self.emit {
                self.diagnostics.push(Diagnostic::new(
                    "E2001",
                    format!("cannot analyze effects of iterator method `{name}`"),
                    site.span().cloned().or_else(|| self.location.clone()),
                ));
            }
            receiver.readonly("unresolved iterator result")
        };
        self.observe();
        result
    }
    fn loop_body(
        &mut self,
        cond: Option<&'a Expr>,
        body: &'a Block,
        empty: Option<bool>,
        iterations: &[Iteration<'a>],
    ) {
        let initial = self.state.clone();
        let dead = empty == Some(true) || cond.and_then(bool_literal) == Some(false);
        self.loops.push(Loop {
            cleanup: self.state.defers.len(),
            breaks: vec![],
            continues: vec![],
        });
        loop {
            let before = self.state.clone();
            if let Some(c) = cond {
                self.expr(c);
            }
            for iteration in iterations {
                match iteration {
                    Iteration::Custom {
                        iterable,
                        pattern,
                        methods,
                        iterator,
                    } => {
                        self.iteration_call(
                            iterable,
                            &methods.next,
                            &methods.next_template,
                            iterator,
                        );
                        let item = self.iteration_call(
                            iterable,
                            &methods.current,
                            &methods.current_template,
                            iterator,
                        );
                        self.define_pattern(pattern, item, true);
                    }
                    Iteration::Sequence {
                        pattern,
                        collection,
                    } => {
                        let item = self.project(collection, &Key::AnyIndex);
                        self.define_pattern(pattern, item, true);
                    }
                }
            }
            let condition_state = self.state.clone();
            let condition_returns = self.state.alive;
            self.state.alive &= !dead;
            self.block(body);
            let mut after = self.state.clone();
            let continues = std::mem::take(&mut self.loops.last_mut().unwrap().continues);
            for mut state in continues {
                state.scopes = before.scopes.clone();
                if after.alive {
                    after.join(&state);
                } else {
                    after = state;
                }
            }
            if !condition_returns || (cond.is_none() && empty == Some(false) && !after.alive) {
                break;
            }
            self.state = before.clone();
            if condition_state.alive {
                self.state.join(&condition_state);
            }
            if after.alive {
                self.state.join(&after);
            }
            if dead
                || !after.alive
                || (before.bindings == self.state.bindings
                    && before.allocations == self.state.allocations
                    && before.many == self.state.many
                    && before.deferred_roots == self.state.deferred_roots
                    && before.heap == self.state.heap
                    && before.globals == self.state.globals)
            {
                break;
            }
        }
        let mut exits = self.loops.pop().unwrap().breaks;
        for exit in &mut exits {
            exit.scopes = initial.scopes.clone();
        }
        if cond.and_then(bool_literal) == Some(true) {
            self.state = initial;
            self.state.alive = false;
            for exit in exits {
                if !self.state.alive {
                    self.state = exit;
                } else {
                    self.state.join(&exit);
                }
            }
        } else {
            for exit in exits {
                if !self.state.alive {
                    self.state = exit;
                } else {
                    self.state.join(&exit);
                }
            }
        }
    }
    fn expr(&mut self, expr: &'a Expr) -> Access {
        let location = self.location.clone();
        self.location = expr.span().cloned().or(location.clone());
        let result = self.expr_inner(expr);
        let result = match self.kind(expr) {
            ValueKind::Scalar | ValueKind::Invalid => Access::default(),
            ValueKind::Never => {
                self.state.alive = false;
                Access::default()
            }
            ValueKind::Reference => result,
        };
        self.location = location;
        self.observe();
        result
    }

    fn closure_body(
        &mut self,
        captures: &'a [ClosureCapture],
        params: &'a [Param],
        body: &'a Block,
        captured_values: Vec<Access>,
    ) {
        let mutable_capture_values = captures
            .iter()
            .zip(&captured_values)
            .filter_map(|(capture, value)| capture.mutable.then_some(value.clone()))
            .collect::<Vec<_>>();
        let captured_bindings = captures
            .iter()
            .map(|capture| self.local_id(&capture.name))
            .collect::<Vec<_>>();
        let closure_state = State {
            bindings: BTreeMap::new(),
            scopes: vec![HashMap::new()],
            globals: self.state.globals.clone(),
            heap: self.state.heap.clone(),
            allocations: self.state.allocations.clone(),
            many: self.state.many.clone(),
            deferred_roots: self.state.deferred_roots.clone(),
            defers: Vec::new(),
            alive: true,
        };

        let outer_state = std::mem::replace(&mut self.state, closure_state);
        let outer_summary = std::mem::take(&mut self.summary);
        let outer_loops = std::mem::take(&mut self.loops);
        let outer_observations = std::mem::take(&mut self.observations);
        let outer_locals = std::mem::take(&mut self.locals);
        let outer_mutated = std::mem::take(&mut self.mutated);
        let outer_attempted = std::mem::take(&mut self.attempted);
        self.summary = Summary::default();

        for (capture, value) in captures.iter().zip(captured_values) {
            let value = if capture.mutable {
                value
            } else {
                value.readonly(&capture.name)
            };
            self.define(
                &capture.name,
                capture as *const ClosureCapture as usize,
                capture.mutable,
                value,
            );
            if capture.mutable {
                self.state
                    .bindings
                    .get_mut(&(capture as *const ClosureCapture as usize))
                    .unwrap()
                    .shared = true;
            }
        }
        // A caller of the closure may pass it any object the closure captured.
        let mut captured_roots = Vec::new();
        for capture in captures {
            let id = capture as *const ClosureCapture as usize;
            let value = self.state.bindings[&id].value.clone();
            for reference in self.project(&value, &Key::Descendant).refs {
                if self.opaque.insert(reference.path.root.clone()) {
                    captured_roots.push(reference.path.root);
                }
            }
        }
        for parameter in params {
            let value = if parameter.ty.as_ref().is_none_or(annotation_may_reference) {
                let root = Root::fresh(parameter as *const Param as usize);
                self.opaque.insert(root.clone());
                Access::root(root)
            } else {
                Access::default()
            };
            self.define(
                &parameter.name,
                parameter as *const Param as usize,
                true,
                value,
            );
        }
        self.observations.push(self.state.clone());
        self.block(body);
        for root in captured_roots {
            self.opaque.remove(&root);
        }
        let mut closure_state = self.observations.pop().unwrap();
        closure_state.join(&self.state);
        for (path, value) in &self.summary.heap {
            closure_state
                .heap
                .entry(path.clone())
                .or_default()
                .union(value);
        }
        let captured_updates = captures
            .iter()
            .zip(captured_bindings)
            .filter_map(|(capture, outer_id)| {
                if !capture.mutable {
                    return None;
                }
                let id = capture as *const ClosureCapture as usize;
                Some((outer_id?, closure_state.bindings.get(&id)?.value.clone()))
            })
            .collect::<Vec<_>>();
        closure_state.bindings.clear();
        let closure_globals = self.summary.globals.clone();
        let mutated_roots = self
            .summary
            .mutations
            .iter()
            .map(|path| path.root.clone())
            .collect::<BTreeSet<_>>();
        let closure_mutations = self
            .summary
            .mutations
            .iter()
            .filter(|path| matches!(path.root, Root::Parameter(_) | Root::Global(_)))
            .cloned()
            .collect::<BTreeSet<_>>();

        let closure_local_ids = self.locals.keys().copied().collect::<BTreeSet<_>>();
        let closure_locals = std::mem::take(&mut self.locals);
        let closure_mutated = self
            .mutated
            .iter()
            .filter(|id| closure_local_ids.contains(*id))
            .copied()
            .collect::<BTreeSet<_>>();
        let closure_attempted = self
            .attempted
            .iter()
            .filter(|id| closure_local_ids.contains(*id))
            .copied()
            .collect::<BTreeSet<_>>();

        self.state = outer_state;
        self.state.join(&closure_state);
        for value in mutable_capture_values {
            let reachable = self.project(&value, &Key::Descendant);
            if reachable
                .refs
                .iter()
                .any(|reference| mutated_roots.contains(&reference.path.root))
            {
                self.defer_mutations(&value);
            }
        }
        for root in &mutated_roots {
            if let Root::Global(name) = root {
                let mut access = Access::root(root.clone());
                if let Some(binding) = self.state.globals.get(name) {
                    access.union(&binding.value);
                }
                self.defer_mutations(&access);
            }
        }
        for name in closure_globals.keys() {
            self.defer_mutations(&Access::root(Root::Global(name.clone())));
        }
        for (id, value) in captured_updates {
            if let Some(binding) = self.state.bindings.get_mut(&id) {
                binding.value.union(&value);
            }
        }
        self.summary = outer_summary;
        self.summary.mutations.extend(closure_mutations);
        for (name, value) in closure_globals {
            self.summary.globals.entry(name).or_default().union(&value);
        }
        self.loops = outer_loops;
        self.observations = outer_observations;
        self.locals = outer_locals;
        self.locals.extend(closure_locals);
        self.mutated = outer_mutated;
        self.mutated.extend(closure_mutated);
        self.attempted = outer_attempted;
        self.attempted.extend(closure_attempted);
    }

    fn expr_inner(&mut self, expr: &'a Expr) -> Access {
        match expr.node() {
            Expr::Interpolated(parts) => {
                for part in parts {
                    if let StringPart::Expression(value) = part {
                        self.expr(value);
                    }
                }
                Access::default()
            }
            Expr::Ident(name) => self
                .facts
                .function_value_sites
                .get(&expr_id(expr))
                .map_or_else(
                    || self.read(expr, name),
                    |name| Access::root(Root::Function(name.clone())),
                ),
            Expr::Array(items) | Expr::Tuple(items) => {
                let result = self.allocate(Root::fresh(expr_id(expr)));
                for (i, item) in items.iter().enumerate() {
                    let value = self.expr(item);
                    self.store(&result, Key::Index(i as i64), value, true);
                }
                result
            }
            Expr::TypedAggregate(value, _) => self.expr(value),
            Expr::Closure {
                captures,
                params,
                body,
                ..
            } => {
                let mut captured_values = Vec::with_capacity(captures.len());
                for capture in captures {
                    captured_values
                        .push(self.read(&Expr::Ident(capture.name.clone()), &capture.name));
                    if self.state.alive
                        && capture.mutable
                        && let Some(id) = self.local_id(&capture.name)
                    {
                        self.attempted.insert(id);
                        self.mutated.insert(id);
                        self.state.bindings.get_mut(&id).unwrap().shared = true;
                    }
                }
                self.closure_body(captures, params, body, captured_values);
                self.allocate(Root::fresh(expr_id(expr)))
            }
            Expr::Record(fields) => {
                let result = self.allocate(Root::fresh(expr_id(expr)));
                for (name, expr) in fields {
                    let value = self.expr(expr);
                    self.store(&result, Key::Field(name.clone()), value, true);
                }
                result
            }
            Expr::Index(value, index) => {
                let access = self.expr(value);
                self.expr(index);
                self.project(&access, &index_key(index))
            }
            Expr::Binary(op, left, right) => {
                let a = self.expr(left);
                if matches!(op, BinOp::And | BinOp::Or) {
                    let skip = bool_literal(left).map(|b| if *op == BinOp::And { !b } else { b });
                    self.branches(skip, |_| Access::default(), |p| p.expr(right));
                    return Access::default();
                }
                let b = self.expr(right);
                if matches!(op, BinOp::Eq | BinOp::NotEq) {
                    return self.equality_call(expr, a, b);
                }
                match op {
                    // Array addition allocates a new outer container, retaining
                    // capabilities of reference-like elements.
                    BinOp::Add => {
                        let result = self.allocate(Root::fresh(expr_id(expr)));
                        let mut children = self.project(&a, &Key::AnyIndex);
                        children.union(&self.project(&b, &Key::AnyIndex));
                        self.store(&result, Key::AnyIndex, children, false);
                        result
                    }
                    _ => Access::default(),
                }
            }
            Expr::MethodCall(receiver, method, args) => {
                let value = self.expr(receiver);
                let mut arguments = vec![];
                for arg in args {
                    arguments.push(self.expr(arg));
                }
                if self.facts.structural_clones.contains(&expr_id(expr)) {
                    return self.allocate(Root::fresh(expr_id(expr)));
                }
                let facts = self.facts;
                if let Some(plan) = facts.clone_plans.get(&expr_id(expr)) {
                    return self.composed_clone(expr, plan, expr_id(expr), Site::default(), &value);
                }
                let inferred_generic_mutation = self.generic_template
                    && matches!(receiver.node(), Expr::Ident(name)
                        if self.generic_mutating_methods
                            .get(name)
                            .is_some_and(|methods| methods.contains(method)));
                let mutating_call =
                    self.facts.mutating_calls.contains(&expr_id(expr)) || inferred_generic_mutation;
                let specialized = self.facts.specializations.get(&expr_id(expr));
                let pending_specialization =
                    specialized.is_some_and(|name| !self.summaries.contains_key(name));
                if pending_specialization {
                    for reference in &value.refs {
                        self.attempted.extend(&reference.locals);
                    }
                }
                if mutating_call
                    && value.refs.is_empty()
                    && let Expr::Ident(name) = receiver.node()
                    && let Some(id) = self.local_id(name)
                {
                    if self.state.bindings[&id].mutable {
                        self.mutated.insert(id);
                    } else if self.emit {
                        self.diagnostics.push(Diagnostic::new(
                            "E1003",
                            format!("cannot mutate through const/read-only access from `{name}`"),
                            receiver.span().cloned().or_else(|| self.location.clone()),
                        ));
                    }
                }
                let target = specialized
                    .filter(|name| self.summaries.contains_key(*name))
                    .or_else(|| self.facts.calls.get(&expr_id(expr)));
                if let Some(name) = target
                    && let Some(summary) = self.summary_for(name)
                {
                    if mutating_call
                        && !summary
                            .mutations
                            .iter()
                            .any(|path| path.root == Root::Parameter(0))
                    {
                        self.mutate(&value, receiver);
                    }
                    let mut call_arguments = Vec::with_capacity(arguments.len() + 1);
                    call_arguments.push(value);
                    call_arguments.extend(arguments);
                    let name = name.clone();
                    if let Some(fields) = self
                        .declarations
                        .functions
                        .get(&name)
                        .map(|f| f.params.as_slice())
                    {
                        for field in fields.iter().skip(call_arguments.len()) {
                            if let Some(default) = &field.default {
                                call_arguments.push(self.default_value(default));
                            }
                        }
                    }
                    let mut result = self.apply_call_summary(expr, &name, summary, &call_arguments);
                    if pending_specialization {
                        self.add_pending_result(expr, &mut result);
                    }
                    return result;
                }
                if mutating_call {
                    self.mutate(&value, receiver);
                }
                match method.as_str() {
                    "empty_like" => self.allocate(Root::fresh(expr_id(expr))),
                    "append" | "prepend" => {
                        self.mutate(&value, receiver);
                        if let Some(item) = arguments.first() {
                            self.store(&value, Key::AnyIndex, item.clone(), false);
                        }
                        value
                    }
                    "unwrap" | "expect" => value,
                    _ => Access::default(),
                }
            }
            Expr::Call(name, args) | Expr::SpecializedCall(name, _, args) => {
                self.call(expr, name, args)
            }
            Expr::AssociatedCall { args, .. } => self.call(expr, "", args),
            Expr::Block(block) | Expr::Capture(block) => self.block(block),
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expr(cond);
                self.branches(
                    bool_literal(cond),
                    |p| p.expr(then_branch),
                    |p| {
                        else_branch
                            .as_deref()
                            .map_or_else(Access::default, |b| p.expr(b))
                    },
                )
            }
            Expr::Try {
                body,
                catch_name,
                catch_block,
            } => self.try_blocks(body, catch_name, catch_block),
            Expr::Match {
                value,
                arms,
                exhaustive,
            } => {
                let value = self.expr(value);
                let initial = self.state.clone();
                let mut joined: Option<State<'a>> = None;
                let mut result = Access::default();
                for arm in arms {
                    self.state = initial.clone();
                    self.state.scopes.push(HashMap::new());
                    if let MatchPattern::Variant { bindings, .. } = &arm.pattern {
                        for (i, name) in bindings.iter().enumerate() {
                            if name != "_" {
                                let access = self.project(&value, &Key::Index(i as i64));
                                self.define(name, name as *const String as usize, false, access);
                            }
                        }
                    }
                    if let Some(guard) = &arm.guard {
                        self.expr(guard);
                        self.state.alive &= bool_literal(guard) != Some(false);
                    }
                    let v = self.block(&arm.body);
                    self.state.scopes.pop();
                    if self.state.alive {
                        result.union(&v);
                        if let Some(joined) = &mut joined {
                            joined.join(&self.state);
                        } else {
                            joined = Some(self.state.clone());
                        }
                    }
                }
                // A `when` without `else` finishes without running an arm when
                // its pattern does not match; keep that path reachable.
                let falls_through = !*exhaustive
                    && !arms.iter().any(|arm| {
                        arm.guard.is_none() && matches!(arm.pattern, MatchPattern::Wildcard)
                    });
                if falls_through && initial.alive {
                    if let Some(joined) = &mut joined {
                        joined.join(&initial);
                    } else {
                        joined = Some(initial.clone());
                    }
                }
                if let Some(joined) = joined {
                    self.state = joined;
                } else {
                    self.state = initial;
                    self.state.alive = false;
                }
                result
            }
            Expr::Propagate(inner) => {
                let entered = self.state.alive;
                let result = self.expr(inner);
                // Propagation may exit here; inspect cleanup with this state,
                // while keeping the normal successor and its unchanged value.
                if self.state.alive {
                    // Only cleanup changes the state, and the copy is as large
                    // as every binding and heap cell.
                    let saved = (!self.state.defers.is_empty()).then(|| self.state.clone());
                    self.cleanup(0);
                    self.save_heap();
                    if let Some(saved) = saved {
                        self.state = saved;
                    }
                }
                self.summary.returns |= entered;
                result
            }
            Expr::Fallback {
                kind,
                value,
                fallback,
            } => {
                let access = self.expr(value);
                let known = if self.facts.fallback_possible.get(&expr_id(fallback)) == Some(&false)
                {
                    Some(true)
                } else {
                    match (kind, value.node()) {
                        (FallbackKind::Nil, Expr::Nil) => Some(false),
                        (
                            _,
                            Expr::Int(_)
                            | Expr::Float(_)
                            | Expr::Char(_)
                            | Expr::Bool(_)
                            | Expr::Str(_)
                            | Expr::Array(_)
                            | Expr::Record(_),
                        ) => Some(true),
                        (FallbackKind::Error, Expr::Nil) => Some(true),
                        _ => None,
                    }
                };
                self.branches(known, |_| access, |p| p.expr(fallback))
            }
            Expr::Unary(UnOp::Await, value) => {
                self.expr(value);
                if self.kind(expr) == ValueKind::Reference {
                    self.allocate(Root::fresh(expr_id(expr)))
                        .readonly(AWAIT_RESULT)
                } else {
                    Access::default()
                }
            }
            Expr::Unary(_, value) | Expr::Cast(value, _) => {
                self.expr(value);
                Access::default()
            }
            Expr::Int(_)
            | Expr::UInt(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Char(_)
            | Expr::Str(_)
            | Expr::Bool(_)
            | Expr::Nil
            | Expr::TypeLiteral(_) => Access::default(),
            Expr::Bytes(_) => self.allocate(Root::fresh(expr_id(expr))),
            Expr::Apply(callee, arguments) => {
                let callable = self.expr(callee);
                let mut result = if self.kind(expr) == ValueKind::Reference {
                    Access::root(Root::fresh(expr_id(expr))).readonly(INDIRECT_RESULT)
                } else {
                    Access::default()
                };
                let mut call_arguments = Vec::with_capacity(arguments.len());
                for argument in arguments {
                    let value = self.expr(&argument.value);
                    self.mutate(&value, &argument.value);
                    result.union(&value);
                    call_arguments.push(value);
                }
                if let Some(signature) = self.facts.indirect_signatures.get(&expr_id(expr)) {
                    let unknown = callable.refs.is_empty()
                        || callable
                            .refs
                            .iter()
                            .any(|reference| !matches!(reference.path.root, Root::Function(_)));
                    let candidates = self
                        .facts
                        .function_values
                        .iter()
                        .filter_map(|(name, actual)| {
                            let selected = unknown || callable.refs.iter().any(|reference| {
                            matches!(&reference.path.root, Root::Function(target) if target == name)
                        });
                            (selected && crate::analysis::type_compatible(signature, actual))
                                .then(|| {
                                    self.summaries
                                        .get(name)
                                        .map(|summary| (name.clone(), summary))
                                })
                                .flatten()
                        })
                        .collect::<Vec<_>>();
                    self.dependencies
                        .extend(candidates.iter().map(|(name, _)| name.clone()));
                    let before = self.state.clone();
                    let mut joined = before.clone();
                    for (name, summary) in candidates {
                        self.state = before.clone();
                        self.apply_call_summary(expr, &name, summary, &call_arguments);
                        if self.state.alive {
                            joined.join(&self.state);
                        }
                    }
                    self.state = joined;
                }
                result
            }
            Expr::BracketApply(_, _) => Access::default(),
            Expr::Located(..) => unreachable!("node() removes source-location wrappers"),
        }
    }
    fn substitute(&self, path: &Path, args: &[Access], site: Site) -> Access {
        let mut result = match &path.root {
            Root::Parameter(i) => args.get(*i).cloned().unwrap_or_default(),
            Root::Global(name) => self.state.globals.get(name).map_or_else(
                || Access::root(path.root.clone()),
                |b| {
                    if b.mutable {
                        b.value.clone()
                    } else {
                        b.value.readonly(name)
                    }
                },
            ),
            Root::Fresh(..) if self.persistent.contains(&path.root) => {
                Access::root(path.root.clone())
            }
            Root::Fresh(id, _) => Access::root(Root::Fresh(*id, site)),
            Root::Function(_) => Access::root(path.root.clone()),
        };
        for key in &path.keys {
            result = self.project(&result, key);
        }
        result
    }
    fn substitute_access(&self, value: &Access, args: &[Access], site: Site) -> Access {
        let mut result = Access::default();
        // Capability variants of one path are adjacent; substitute it once.
        let mut cached: Option<(&Path, Access)> = None;
        for reference in &value.refs {
            if cached
                .as_ref()
                .is_none_or(|(path, _)| *path != &reference.path)
            {
                cached = Some((
                    &reference.path,
                    self.substitute(&reference.path, args, site),
                ));
            }
            if let Some((_, substituted)) = &cached {
                result.union_through(substituted, reference);
            }
        }
        result
    }
    fn apply_heap(&mut self, summary: &Summary, args: &[Access], site: Site) {
        for (path, value) in &summary.heap {
            let Some((key, parents)) = path.keys.split_last() else {
                continue;
            };
            let access = self.substitute(
                &Path {
                    root: path.root.clone(),
                    keys: parents.into(),
                },
                args,
                site,
            );
            let value = self.substitute_access(value, args, site);
            self.store(
                &access,
                key.clone(),
                value,
                matches!(path.root, Root::Fresh(..)) && !self.persistent.contains(&path.root),
            );
        }
    }
    fn call(&mut self, expr: &'a Expr, name: &str, given: &'a [CallArgument]) -> Access {
        let name = self
            .facts
            .calls
            .get(&expr_id(expr))
            .map_or(name, String::as_str)
            .to_owned();
        let fields = self
            .declarations
            .functions
            .get(&name)
            .map(|f| f.params.as_slice())
            .or_else(|| self.declarations.constructors.get(&name).copied());
        let mut args = vec![Access::default(); fields.map_or(given.len(), <[StructField]>::len)];
        let bindings = fields.map(|fields| crate::arguments::bind(&name, fields, given));
        let mut seen = BTreeSet::new();
        for (i, argument) in given.iter().enumerate() {
            let index = bindings.as_ref().map_or(Some(i), |b| b.by_argument[i]);
            let access = self.expr(&argument.value);
            if let Some(index) = index
                && let Some(arg) = args.get_mut(index)
            {
                *arg = access;
                seen.insert(index);
            }
        }
        if let Some(fields) = fields {
            for (i, field) in fields.iter().enumerate() {
                if !seen.contains(&i)
                    && let Some(default) = &field.default
                {
                    args[i] = self.default_value(default);
                }
            }
        }
        if self.kind(expr) == ValueKind::Invalid {
            return Access::default();
        }
        let specialized = self.facts.specializations.get(&expr_id(expr));
        let pending_specialization =
            specialized.is_some_and(|name| !self.summaries.contains_key(name));
        let summary = specialized
            .and_then(|name| self.summary_for(name))
            .or_else(|| self.summary_for(&name));
        if pending_specialization {
            for argument in &args {
                for reference in &argument.refs {
                    self.attempted.extend(&reference.locals);
                }
            }
        }
        if self.declarations.constructors.contains_key(&name) {
            let result = self.allocate(Root::fresh(expr_id(expr)));
            for (i, (field, value)) in fields.unwrap().iter().zip(args).enumerate() {
                // A field declared with a scalar type cannot hold a reference,
                // even where a generic template body has no type facts.
                let value = if field.ty.as_ref().is_none_or(annotation_may_reference) {
                    value
                } else {
                    Access::default()
                };
                self.store(&result, Key::Field(field.name.clone()), value.clone(), true);
                self.store(&result, Key::Index(i as i64), value, true);
            }
            return result;
        }
        let import_name = self
            .facts
            .symbol_names
            .get(&name)
            .map_or(name.as_str(), String::as_str);
        if let Ok(import) = crate::runtime::NativeImport::named(import_name) {
            for index in import.mutating_parameters() {
                if let Some(access) = args.get(*index) {
                    self.mutate(access, given.get(*index).map_or(expr, |arg| &arg.value));
                }
            }
            if name == "fmt::write" {
                return args.first().cloned().unwrap_or_default();
            }
            let result = self.allocate(Root::fresh(expr_id(expr)));
            return if import.is_registered() {
                result.readonly(NATIVE_RESULT)
            } else {
                result
            };
        }
        if let Some(summary) = summary {
            let mut result = self.apply_call_summary(expr, &name, summary, &args);
            if pending_specialization {
                self.add_pending_result(expr, &mut result);
            }
            return result;
        }
        Access::default()
    }

    /// The body and plan of a derived `clone` to analyze again at a call, so
    /// that which fields share a copy follows from what that receiver holds.
    fn derived_plan(&self, name: &str) -> Option<(usize, &'a ClonePlan)> {
        let (body, plan) = self.derive(name)?;
        // A large copy is one abstract object wherever it is analyzed.
        (position_count(&plan.shape) <= MAX_DISTINCT_POSITIONS
            && self.copies_containers(plan, MAX_INLINED_DERIVES))
        .then_some((body, plan))
    }

    /// The body and plan of a derived `clone`.
    fn derive(&self, name: &str) -> Option<(usize, &'a ClonePlan)> {
        let facts = self.facts;
        let declarations = self.declarations;
        let body = declarations.functions.get(name)?.body.tail.as_deref()?;
        if !matches!(body.node(), Expr::MethodCall(_, called, _) if called == DERIVE_CLONE_METHOD) {
            return None;
        }
        Some((expr_id(body), facts.clone_plans.get(&expr_id(body))?))
    }

    /// Whether a derived copy, or one nested in it up to `depth`, makes a
    /// container that may hold references. Only those can share.
    fn copies_containers(&self, plan: &ClonePlan, depth: usize) -> bool {
        let CloneShape::Fields(fields) = &plan.shape else {
            return false;
        };
        if fields
            .iter()
            .any(|(_, field)| position_count(field) > usize::from(contains_only_a_call(field)))
        {
            return true;
        }
        depth > 1
            && plan.leaves.iter().any(|leaf| {
                self.derive(leaf.callee())
                    .is_some_and(|(_, plan)| self.copies_containers(plan, depth - 1))
            })
    }

    /// The result of a composed clone of `source`: fresh containers whose
    /// positions hold what the selected `clone` methods return for the values at
    /// those positions. A method may return its receiver, so the result is only
    /// as independent as its callees make it. The containers are allocated by
    /// `origin` and delivered through `site`.
    fn composed_clone(
        &mut self,
        expr: &Expr,
        plan: &ClonePlan,
        origin: usize,
        site: Site,
        source: &Access,
    ) -> Access {
        let mut copy = Copying {
            plan,
            origin,
            site,
            position: 0,
            shared: self.shared_positions(&plan.shape, source),
        };
        self.copy_position(expr, &mut copy, &plan.shape, source)
    }

    /// For each position of a copy, the position whose container stands for it.
    /// One traversal copies a container once however often it reaches it, so
    /// positions of one type whose sources may be the same object share a copy.
    fn shared_positions(&self, shape: &CloneShape, source: &Access) -> Vec<usize> {
        // Position 0 is the expression itself.
        let mut positions = vec![None];
        self.collect_positions(shape, source, &mut positions);
        if position_count(shape) > MAX_DISTINCT_POSITIONS {
            return vec![0; positions.len()];
        }
        fn find(parents: &mut [usize], mut position: usize) -> usize {
            while parents[position] != position {
                parents[position] = parents[parents[position]];
                position = parents[position];
            }
            position
        }
        let mut parents: Vec<_> = (0..positions.len()).collect();
        // The first position of a type found holding each identity.
        let mut holders: BTreeMap<(&str, Identity), usize> = BTreeMap::new();
        let containers = || {
            positions
                .iter()
                .enumerate()
                .filter_map(|(position, entry)| Some((position, entry.as_ref()?)))
        };
        for (position, (ty, access)) in containers() {
            // An unknown object may be the source of any position of its type.
            if access.refs.iter().any(may_be_any_object) {
                for (other, _) in containers().filter(|(_, (other, _))| other == ty) {
                    let first = find(&mut parents, other);
                    let second = find(&mut parents, position);
                    parents[first.max(second)] = first.min(second);
                }
            }
            let mut identities = Vec::new();
            for reference in &access.refs {
                if matches!(reference.path.root, Root::Function(_)) {
                    continue;
                }
                identities.push(Identity::Path(&reference.path));
                if self.may_be_external(reference) {
                    identities.push(Identity::External);
                }
            }
            if identities.is_empty() {
                identities.push(Identity::Untracked);
            }
            for identity in identities {
                let holder = *holders.entry((ty, identity)).or_insert(position);
                let first = find(&mut parents, holder);
                let second = find(&mut parents, position);
                parents[first.max(second)] = first.min(second);
            }
        }
        (0..positions.len())
            .map(|position| find(&mut parents, position))
            .collect()
    }

    /// Whether a reference may reach an object that another such reference also
    /// reaches under a different name: one from outside this body.
    fn may_be_external(&self, reference: &Reference) -> bool {
        match &reference.path.root {
            Root::Parameter(_) | Root::Global(_) => true,
            root => self.persistent.contains(root) || self.opaque.contains(root),
        }
    }

    /// Lists the positions of a copy in the order `copy_position` numbers them,
    /// with the type and source of each container that may hold references.
    fn collect_positions(
        &self,
        shape: &CloneShape,
        source: &Access,
        positions: &mut Vec<Option<(String, Access)>>,
    ) {
        // Containers of scalars cannot pass references between positions, so
        // one abstract object stands for all of them.
        let container = |positions: &mut Vec<_>| {
            positions.push(Some(if shape.is_composed() {
                (without_nil(shape).encode(), source.clone())
            } else {
                (String::new(), Access::default())
            }));
        };
        match shape {
            CloneShape::Scalar => {}
            CloneShape::Nullable(inner) => self.collect_positions(inner, source, positions),
            CloneShape::Leaf(_) => positions.push(None),
            CloneShape::Array(element) => {
                container(positions);
                let item = self.project(source, &Key::AnyIndex);
                self.collect_positions(element, &item, positions);
            }
            CloneShape::Tuple(items) => {
                container(positions);
                for (index, item) in items.iter().enumerate() {
                    let source = self.project(source, &Key::Index(index as i64));
                    self.collect_positions(item, &source, positions);
                }
            }
            CloneShape::Fields(fields) => {
                container(positions);
                for (name, field) in fields {
                    let source = self.project(source, &Key::Field(name.clone()));
                    self.collect_positions(field, &source, positions);
                }
            }
        }
    }

    /// The container standing for the next position of a copy.
    fn copied_container(&mut self, copy: &mut Copying<'_>) -> Access {
        copy.position += 1;
        let allocation = Site {
            expr: copy.origin,
            position: nested_position(copy.site.position, copy.shared[copy.position]),
        };
        self.allocate(Root::Fresh(allocation, copy.site))
    }

    fn copy_position(
        &mut self,
        expr: &Expr,
        copy: &mut Copying<'_>,
        shape: &CloneShape,
        source: &Access,
    ) -> Access {
        match shape {
            CloneShape::Scalar => Access::default(),
            // nil is kept without a call.
            CloneShape::Nullable(inner) => self.branches(
                None,
                |_| Access::default(),
                |pass| pass.copy_position(expr, copy, inner, source),
            ),
            CloneShape::Array(element) => {
                let result = self.copied_container(copy);
                let item = self.project(source, &Key::AnyIndex);
                // The array may be empty or hold any number of values.
                let value = self.branches(
                    None,
                    |_| Access::default(),
                    |pass| pass.copy_position(expr, copy, element, &item),
                );
                let repeated = self.project(&value, &Key::Descendant);
                self.state
                    .many
                    .extend(repeated.refs.into_iter().map(|r| r.path.root));
                self.store(&result, Key::AnyIndex, value, false);
                result
            }
            CloneShape::Tuple(items) => {
                let result = self.copied_container(copy);
                for (index, item) in items.iter().enumerate() {
                    let key = Key::Index(index as i64);
                    let source = self.project(source, &key);
                    let value = self.copy_position(expr, copy, item, &source);
                    self.store(&result, key, value, true);
                }
                result
            }
            CloneShape::Fields(fields) => {
                let result = self.copied_container(copy);
                for (index, (name, field)) in fields.iter().enumerate() {
                    let key = Key::Field(name.clone());
                    let source = self.project(source, &key);
                    let value = self.copy_position(expr, copy, field, &source);
                    self.store(&result, key, value.clone(), true);
                    self.store(&result, Key::Index(index as i64), value, true);
                }
                result
            }
            CloneShape::Leaf(index) => {
                copy.position += 1;
                // What each position receives is kept apart.
                let site = Site {
                    expr: expr_id(expr),
                    position: nested_position(copy.site.position, copy.position),
                };
                let leaf = &copy.plan.leaves[*index];
                let instance = leaf
                    .instance
                    .as_deref()
                    .filter(|name| self.summaries.contains_key(*name));
                let pending = leaf.instance.is_some() && instance.is_none();
                if pending {
                    for reference in &source.refs {
                        self.attempted.extend(&reference.locals);
                    }
                }
                let name = instance.unwrap_or(&leaf.method);
                let Some(summary) = self.summary_for(name) else {
                    return Access::default();
                };
                let mut result =
                    self.apply_call_at(expr, site, name, summary, std::slice::from_ref(source));
                if pending {
                    self.add_pending_result(expr, &mut result);
                }
                result
            }
        }
    }

    /// Struct `==` and `!=` call an `Eq::equals` method, so its effects apply
    /// to both operands. Other comparisons have no effects.
    fn equality_call(&mut self, expr: &Expr, left: Access, right: Access) -> Access {
        let specialized = self.facts.specializations.get(&expr_id(expr));
        if specialized.is_some_and(|name| !self.summaries.contains_key(name)) {
            for reference in left.refs.iter().chain(&right.refs) {
                self.attempted.extend(&reference.locals);
            }
        }
        let target = specialized
            .filter(|name| self.summaries.contains_key(*name))
            .or_else(|| self.facts.calls.get(&expr_id(expr)));
        if let Some(name) = target
            && let Some(summary) = self.summary_for(name)
        {
            let name = name.clone();
            self.apply_call_summary(expr, &name, summary, &[left, right]);
        }
        Access::default()
    }

    /// A call to a generic instance that does not exist yet is analyzed through
    /// its template summary, where unresolved trait methods such as `clone`
    /// contribute no result. Generic expansion runs this pass on such a program
    /// only when the round already failed with other diagnostics; the accepted
    /// final program has every instance. The placeholder therefore only keeps
    /// those diagnostics free of noise: an independent value must not be
    /// reported as an unmutated `var`. Aliases to read-only arguments remain in
    /// the result and are still rejected.
    fn add_pending_result(&mut self, expr: &Expr, result: &mut Access) {
        let fresh = self.allocate(Root::fresh(expr_id(expr)));
        result.union(&fresh);
    }

    fn apply_call_summary(
        &mut self,
        expr: &Expr,
        name: &str,
        summary: &Summary,
        args: &[Access],
    ) -> Access {
        self.apply_call_at(expr, Site::of(expr), name, summary, args)
    }

    /// Applies a call's effects, naming the objects it allocates after `site`.
    fn apply_call_at(
        &mut self,
        expr: &Expr,
        site: Site,
        name: &str,
        summary: &Summary,
        args: &[Access],
    ) -> Access {
        if let [receiver] = args
            && self.inlined_derives.len() < MAX_INLINED_DERIVES
            && !self.inlined_derives.iter().any(|active| active == name)
            && let Some((body, plan)) = self.derived_plan(name)
        {
            self.inlined_derives.push(name.to_owned());
            let result = self.composed_clone(expr, plan, body, site, receiver);
            self.inlined_derives.pop();
            return result;
        }
        let asynchronous = self
            .declarations
            .functions
            .get(name)
            .is_some_and(|function| function.asynchronous);
        let deferred_mutations = if asynchronous {
            let mut mutations = summary
                .mutations
                .iter()
                .filter_map(|path| match &path.root {
                    Root::Parameter(index) => args.get(*index).cloned(),
                    Root::Global(name) => {
                        let mut access = self.substitute(
                            &Path {
                                root: path.root.clone(),
                                keys: vec![],
                            },
                            args,
                            site,
                        );
                        access.union(&Access::root(Root::Global(name.clone())));
                        Some(access)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            for name in summary.globals.keys() {
                let root = Root::Global(name.clone());
                let mut access = self.substitute(
                    &Path {
                        root: root.clone(),
                        keys: vec![],
                    },
                    args,
                    site,
                );
                access.union(&Access::root(root));
                mutations.push(access);
            }
            mutations
        } else {
            Vec::new()
        };
        let result = self.apply_summary(expr, site, summary, args);
        for access in deferred_mutations {
            self.defer_mutations(&access);
        }
        result
    }

    fn apply_summary(
        &mut self,
        expr: &Expr,
        site: Site,
        summary: &Summary,
        args: &[Access],
    ) -> Access {
        for root in &summary.allocations {
            if let Root::Fresh(id, _) = root {
                self.allocate(Root::Fresh(*id, site));
            }
        }
        for root in &summary.many {
            let access = self.substitute(
                &Path {
                    root: root.clone(),
                    keys: vec![],
                },
                args,
                site,
            );
            self.state
                .many
                .extend(access.refs.into_iter().map(|r| r.path.root));
        }
        for root in &summary.deferred_roots {
            let mut access = self.substitute(
                &Path {
                    root: root.clone(),
                    keys: vec![],
                },
                args,
                site,
            );
            if matches!(root, Root::Global(_)) {
                access.union(&Access::root(root.clone()));
            }
            self.defer_mutations(&access);
        }
        // Validate before and after writes because actual arguments may alias.
        for path in &summary.mutations {
            let access = self.substitute(path, args, site);
            self.mutate(&access, expr);
        }
        self.apply_heap(summary, args, site);
        for path in &summary.mutations {
            let access = self.substitute(path, args, site);
            self.mutate(&access, expr);
        }
        for (name, value) in &summary.globals {
            let value = self.substitute_access(value, args, site);
            self.retain_deferred_store(&Access::root(Root::Global(name.clone())), &value);
            if let Some(binding) = self.state.globals.get_mut(name) {
                binding.value.union(&value);
            }
            self.summary
                .globals
                .entry(name.clone())
                .or_default()
                .union(&value);
        }
        let result = self.substitute_access(&summary.returned, args, site);
        if !summary.returns {
            self.state.alive = false;
        }
        result
    }
}
fn bool_literal(expr: &Expr) -> Option<bool> {
    match expr.node() {
        Expr::Bool(b) => Some(*b),
        _ => None,
    }
}
fn index_key(expr: &Expr) -> Key {
    match expr.node() {
        Expr::Int(i) => Key::Index(*i),
        Expr::Str(s) => Key::Field(s.clone()),
        _ => Key::AnyIndex,
    }
}
fn range_empty(start: &Expr, end: &Expr, step: Option<&Expr>) -> Option<bool> {
    match (start.node(), end.node(), step.map(Expr::node)) {
        (Expr::Int(a), Expr::Int(b), None) => Some(a >= b),
        (Expr::Int(a), Expr::Int(b), Some(Expr::Int(s))) => {
            Some(*s == 0 || if *s > 0 { a >= b } else { a <= b })
        }
        _ => None,
    }
}
