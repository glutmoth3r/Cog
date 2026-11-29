# Semantic contracts and future boundaries

This page distinguishes enforced behavior, current limits, accepted future work,
and unresolved design questions. Implemented syntax is documented in
[language](LANGUAGE.md) and [errors](ERRORS.md). A proposed example below does not
imply compiler support.

Executable contracts are in [tests/semantic_contracts.rs](../tests/semantic_contracts.rs)
and [tests/build_input_contracts.rs](../tests/build_input_contracts.rs). Test-name
prefixes are stable contract IDs; these two suites currently contain 145 active
tests. Feature regressions also exist in separate suites. A negative semantic test
must parse first: missing syntax is not a successful type/phase check. Output
observations pass through bytecode encode/decode and VM execution.

Status labels have specific meanings here: **implemented contract** is enforced
today; **intentional design decision** is a chosen language or architecture rule
supported by code, tests, or an owner decision; **current implementation
limitation** describes what the implementation cannot do and makes no schedule
promise; **planned feature** is an accepted direction for development, not a delivery
date; **open design question** has no settled contract. An unsupported feature is
not automatically planned.

## Implemented invariants

| Contract IDs | Enforced behavior |
| --- | --- |
| try_01..07 | First unhandled protected Error stops lexical try; no dynamic handler inheritance; existing Error loads and arguments are observations; ordinary return observes locally; patterns inspect without clearing stored Error |
| cleanup_01..05 | Return snapshot before LIFO cleanup; normal cleanup failure becomes primary; active primary and secondary failures survive propagation; remaining defers run |
| poison_01..06 | Normal type and Error state are orthogonal; strict eager operations preserve the first cause; aggregate leaves do not recursively poison containers; typed consumers observe needed components |
| poison_07..09 | Lazy nil/Error fallbacks are distinct; a selected RHS Error uses the surrounding lexical handler |
| propagate_01..06 | !! evaluates once, passes normal/nil unchanged, bypasses catches in its function, relays through synchronous callers to the nearest caller handler or host, restores caller operands, and performs cleanup; async tasks report propagation through await |
| nil_01..02, tail_01..08 | Singleton nil, unified tails/discard, every normal result exit checked, cleanup snapshots, no loop/defer result collection |
| binding_01..05, sequence_01 | Reachable mutating use for local var, available static inference, const access restrictions, transitive mutating calls, method capability checks |
| flow_01 | Excluding Error does not remove nullable from the declared normal type |
| nullable_01/04/05/07/08 | Nullable boundaries remain declared; nonterminal arms and writes of possibly-nil values do not exclude nil; Error exclusion and !! do not unwrap nil; ?? can produce a nonnullable normal result |
| phase_01..07, phase_10..17, comptime_01..03 | Scalars, arrays, tuples, structs, and enums evaluate before runtime lowering. Type-valued bindings substitute recursively into annotations and are erased. Patterns and recovery operators preserve computational Error boundaries. Phase checks reject runtime inputs and forbidden effects. Comptime callables are omitted from runtime artifacts. |

**Intentional design decision:** Error is a computational state of an expression
with normal type T; no mandatory `Result`/union/throws annotation is introduced.
Compiler recovery poison is a separate invalid-source marker. Static violations
cannot be caught. A computational failure does not automatically stop every
statement outside an observing boundary.

Conceptual facts are `normal_type + error_state + normal_control_flow`, independent
of mutability. **Planned feature:** inferred may-error metadata is a future direction,
not a complete fallibility system. A normal array/struct/enum can contain Error leaves.
Typed consumption must not mistake a poisoned component for its normal type.

Try restores the lexical operand-stack baseline and runs exited cleanup without
rolling back side effects. Explicit inspection handles its operand before outer
observation. Ordinary return still observes locally; !! is a distinct control-flow
exit that relays through synchronous callers. Its normal type is unchanged, and
cleanup failures retain primary/secondary information. Async task completion is a
propagation boundary. **Current implementation limitation:** complete source
provenance and a public suppressed-error API are absent. **Open design questions:**
fatal cleanup precedence and diagnostic storage bounds remain unresolved.

**Intentional design decision:** `const` forbids mutation through its access path;
`var` does not imply dynamic typing.
Reference-like assignment shares without moves, and aliases cannot increase access
capability. A const alias observes an existing mutable alias. The mutability pass
tracks paths, returned aliases, containers, and inferred recursive/transitive effects.
**Current implementation limitation:** joins, unknown indices, repeated allocation
sites, and paths deeper than four selectors are conservative; acceptance of every
safe program is not guaranteed. Resource handle
use mutates a host resource, not its immutable Cog token. Bytes/builders are
mutable Cog heap values. Const alone does not prove all reachable memory immutable
for a JIT.

Aggregate construction and writes to array/tuple positions and record fields retain
Error values at their leaves. The aggregate keeps its normal type; an Error in the
receiver or index still propagates without mutation. Collection values such as Map
follow the same leaf rule. Reads preserve a stored Error until an operation consumes
that component. JSON has no Error wire representation: `json::stringify` returns an
encountered Error unchanged, and its private output buffer is discarded on failure.
Cycle and resource-limit behavior remain separate serialization contracts.

## Implemented: normal-type and Error flow facts

The checker keeps each binding's declared normal type separate from its
path-sensitive effective normal type and independent Error-exclusion fact.
Initialization or assignment with a value whose static type excludes nil narrows
a `T?` binding to T on that path. A terminating nil arm narrows its normal
successor to T; a positive type pattern narrows inside its matched arm.
Reads use the effective type while writes remain checked against the declared
contract. No cast is needed after a valid proof.

The following is accepted and checked through successor refinement:

```text
fn required(value: int?) -> int {
    when value is nil { return 0; }
    value
}
```

| Contract ID | Behavior |
| --- | --- |
| nullable_02 | Returning nil arm narrows the normal successor |
| nullable_03 | Terminal crash in nil arm narrows the normal successor |
| nullable_06 | Nil exclusion preserves independent Error identity/payload/state |
| nullable_09 | Positive type arm narrows return/tail; later writes invalidate the fact |
| nullable_10 | A statically non-nil initializer or assignment narrows the binding; writes that may store nil, and joins with an unwritten path, do not |
| nullable_11 | An unannotated global var has its initializer type; a dynamic write anywhere in the program makes it dynamic, including forward closure writes and generic instances; calls end its flow proofs |
| flow_02 | A terminating Error arm excludes Error on its normal successor |
| flow_03 | Calls invalidate mutable refinements when their effects are unknown |

A nonterminating arm joins with unmatched paths and does not exclude nil/Error.
Reassignment replaces the binding's facts: it keeps a non-nil proof only for the
written value, never for a binding assigned in a `defer` block. Loops discard the
proofs of the bindings they assign before they are entered. Calls and method calls,
including struct equality and the iteration protocol, and `await` conservatively
invalidate facts for mutable globals and mutably captured locals because effect
summaries are not available. A parameter or field default is checked without the
facts of other code, and a match guard prevents a pattern from narrowing a global
or captured scrutinee that the guard may rebind. The paths on which an Error skips
every branch join the others when execution continues: an unmatched Error scrutinee
or an Error guard of a value `match` or `when`, and an Error condition of a value
`if`, even when all branches return. An exhaustive statement `match` instead passes
its unmatched Error to the enclosing `catch` or returns it, as a statement `if` does,
and so does every statement `match` or `when` with a guard Error. The arm tails of a
statement `match` or `when` are statements, so an Error that runs no branch there
leaves in the same way. Assignments in every normally completing arm of an exhaustive
statement therefore prove a binding after it. The argument of `err::kind` and `err::message` is a value even inside `try`.
Fields and elements are never narrowed. Global types converge precisely, with each
repeated analysis charged to the specialization budget.
Conditional/match joins retain only facts common to every normally reachable exit;
shadow bindings have separate identities. Excluding nil does not exclude Error,
and excluding Error does not exclude nil. Refinement is knowledge, not mutation
of a stored value or an additional observing boundary.

`flow_02` and `nullable_06` are active regressions. A checker unit test verifies
that normal-type and Error-exclusion facts join independently; the end-to-end
contracts also verify preserved Error identity/payload and that excluding Error
does not permit a nullable value at a nonnullable return.

## Implemented: typed arrays and tuples

- `T[]` is a homogeneous dynamic-length array. Nonempty literals infer their element
  type recursively, including empty nested arrays when a sibling makes the type
  unambiguous. An empty literal needs an annotation, a typed parameter/result, a
  compatible assignment, or another known type context; otherwise it is diagnosed.
  There is no implicit `any[]`.
- Element contracts are invariant and checked for construction, indexing, assignment,
  append/prepend, nested arrays, aliases, and explicitly typed function parameters,
  results, and fields. Unannotated parameters/results remain dynamic, while the
  shared array object retains its runtime element type. An incompatible mutation
  through dynamic code returns `TypeMismatch` without changing the array.
- `(int, str)` is a heterogeneous fixed-shape tuple. Tuple literals have two or more
  elements, numeric positions such as `.0`/`.1`, and fixed per-position types. Empty
  and single-element tuple forms are unsupported. Recursive tuple binding patterns
  are supported in local `const`/`var` declarations and collection `for` clauses;
  function parameter destructuring remains unsupported. A declaration evaluates its
  right-hand side once, and an optional type annotation describes the complete tuple.
  `()` remains an empty argument list; nil retains the unit-like role.
- Tuple assignment and array assignment share reference-like storage. Mutating one
  alias is visible through the others; `const` restricts mutation through its path.

Contracts collection_01..12, `collection_error_elements_use_the_error_nominal_type`,
tuple_01..03, and clone_01..02 are active regressions. `.clone()` follows the
[composed clone](#implemented-composed-and-derived-clone) contract and preserves
array and tuple type contracts.

## Implemented: composed and derived `Clone`

- The compiler is the only implementation of `clone::Clone` for arrays and tuples.
  An array, tuple, or nilable type is `Clone` when its parts are, either directly
  or through a bound.
- The method name `clone` is reserved on arrays and tuples. `Clone`
  implementations, and any other trait or inherent extension declaring `clone`,
  are rejected for these targets, including nilable forms, aliases, and computed
  types.
- `extend Struct with Clone;` derives a field-wise method. It is accepted only in
  the struct's module, every field type must be `Clone`, and a generic derive is
  checked from its declared bounds even when it is not instantiated. Nothing is
  derived implicitly, and no other trait can be derived.
- Each part that is not a primitive or a container is copied by the method of the
  implementation proving it `Clone`, never by name alone. Generic implementations
  are specialized for the part.
- One traversal copies all containers of one value (including the fields of one
  derived struct) with one identity memo and a depth budget of 64. A shared
  container is copied once and stays shared. Cycles and excess depth are
  `ResourceLimit` Errors. The traversal finishes, and releases every borrow of the
  source, before the first implementation runs.
- The memo does not cross an implementation call. A derived or written `clone` of
  a part starts its own traversal, so a container shared between two such parts,
  or between one and the enclosing value, is copied by each.
- Implementations then run left to right, depth first, once per position of the
  copy. `nil` and Errors already in the source are kept without a call. A returned
  Error stays at its position. A propagating return discards the partial copy and
  reaches the lexical handler or the caller, as for an ordinary call.
- Mutation analysis applies the effects of the selected methods and makes the
  result alias whatever they return. `Clone` alone never proves a fresh result.
- Mutation analysis gives each container position of a copy its own object, also
  across function summaries. Positions of one type share an object when their
  sources may be the same container: they reach one path, or each may reach an
  object not allocated in the analyzed body (a parameter, a global, or a closure
  parameter or capture). A source that is the result of an indirect call, a
  registered native call or `await` may be any container of its type.
  A derived `clone` is analyzed again on the receiver of a call, up to two derived
  structs deep; otherwise its summary assumes sharing between fields of one type.
  A copy with more than 32 positions holding references is one object.
- Recursion through implementations or derived structs is ordinary recursion,
  bounded by the call frame limit.
- VM, JIT, and native AOT run the same bytecode. The traversal is a compiler-private
  native and needs no new instruction or artifact format. WASI rejects it, so it
  supports only a direct or nilable call of one implementation. Compile-time code
  cannot call implementations.

## Implemented: call frame limit

- Every VM, JIT and native AOT execution bounds its nested calls, to 10,000 frames
  unless an embedder sets another bound or removes it.
- A call that exceeds the bound is `ResourceLimit` (`call stack`). Compiled code
  reports it at the same call, with the same trace, as the interpreter.
- A call frame limit alone does not disable compiled code.
- Each async task has its own frames. Chains of awaiting tasks are bounded by the
  task table instead.
- WASI commands keep their separate fixed depth of 64.

See [call frame limit](RUNTIME.md#call-frame-limit).

## Current limitations: fixed-size arrays and trait associated types

- `T[N]` is unsupported. Its size, layout, materialization, and resource limits do
  not yet have an accepted contract.
- Trait associated types are not implemented. Type-associated functions such as
  `Type::new()` are a separate feature implemented by receiverless methods in
  `extend` declarations. Generic extension methods and generic trait
  implementations use static receiver matching and monomorphization. No implicit
  dynamic type or runtime trait object is introduced.
  Associated types have no scheduled implementation in the roadmap.
- Clone does not transfer ownership, provide a borrow checker, or add lifetime
  syntax. Copy-on-write or reference counting may optimize observable independence.

Contracts clone_01..02 are active regressions.

## Implemented: comptime evaluation and functions

Global and local `@comptime const name[: T] = expression;` bindings are evaluated after
name resolution and before runtime lowering. Scalar literals, earlier comptime
bindings, arithmetic, comparisons, boolean operators, unary operators, and string
concatenation are supported. `==` and `!=` on a struct, or on any array, tuple,
or enum value holding one, are compile errors: struct equality is the type's
`eq::Eq` implementation, which runs only at runtime, so the evaluator never
substitutes a field comparison. Comparison with `nil` remains available.
Aggregate expressions include array and tuple
literals, struct and enum constructors, array indices, literal tuple positions,
field reads, built-in array and string `len`, and enum matches. Constructors can
be nested, use named arguments, and use struct field defaults. Struct field reads
apply the defining module's visibility rules. Enum match guards see the current
arm's payload bindings. Compile-time functions support aggregate parameters and
results, named/default arguments, local bindings, returns, `if`, and recursion
within deterministic evaluator limits.

Scalar results become runtime literals. Aggregate results use existing typed
literals and resolved constructors, preserving the type of empty and nullable
arrays, tuples, and generic structs. Each global named aggregate initializes one
read-only runtime object. Each local named aggregate initializes one per execution
of its declaration. Repeated subvalues are materialized independently. The usual
mutability rules apply, and cloneable arrays and tuples can be copied with
`.clone()`. VM, JIT, and native AOT use the same materialized bytecode. WASI
supports arrays within its supported types and reports tuples and enums as
unsupported.

Comptime-only function definitions are omitted from
runtime code. Top-level `@comptime const T: type = ...;` bindings can name primitive,
nominal, array, tuple, and nullable types used by later annotations. These compiler
type values are substituted recursively and removed before runtime lowering; they
cannot be stored as runtime values. Runtime functions may declare inferred
compile-time type parameters, which are specialized and erased before runtime
lowering as described below.

Runtime parameters/locals/globals cannot flow into comptime evaluation, and ordinary
functions remain runtime-only even when pure. Phase checks visit dead branches.
Native calls inside comptime functions are rejected. Recoverable division-by-zero
and integer-overflow results flow as Error values through scalar operations and
comptime calls. `when`/`match` patterns can inspect these errors inside a comptime
function; an unhandled Error at a `comptime` binding root is a compile diagnostic.
`try`/`catch` and `!!` work in
@comptime const functions: `!!` bypasses a catch in its own function and relays
through comptime calls to the caller's lexical handler. An unhandled propagation
reaches the initializer root as a compile diagnostic; using `!!` directly at an
initializer root is rejected.
Lazy `??` and `?!` select nil and Error fallbacks in compile-time expressions.
`!!` propagation bypasses either fallback. An Error in a materialized aggregate
is reported as a compile diagnostic, as is evaluator step, depth, or allocation
budget exhaustion. Materialized data has a separate depth limit of 48 and remains
subject to compiler syntax, bytecode, and verifier limits. Type parameters on compile-time functions,
mutation statements, loops, tuple destructuring, and array, tuple, or enum
equality remain outside the subset. Struct equality without `Eq` currently
evaluates to `false` at compile time.
`comptime const` without the `@` attribute prefix is invalid syntax.

## Current comptime boundaries and indirect callable contracts

The implemented phase rules and callable behavior below define the current
boundary; unsupported data forms remain implementation limitations.

- `@comptime const name[: T] = expression;` is a standalone local/global binding.
  Its initializer is evaluated before runtime lowering and its computed result is
  not reassigned.
- Phase is Runtime or Comptime and is checked before dead-code elimination.
  Runtime information cannot flow into Comptime. Runtime-representable computed
  values may flow from Comptime to Runtime after materialization.
- Ordinary fn is runtime-only in v1, even when pure; @comptime fn is compile-time-only.
  Direct calls enforce this boundary. Comptime-only functions cannot be used as
  runtime values or passed through an alias/container. Runtime artifacts have no
  CT-only entries.
- Ordinary local const/var inside an `@comptime fn` execute in its current phase
  without a modifier on every statement. Reassignment statements remain
  unimplemented; `@comptime var` is not yet supported.
  Compiler-only TypeValue/reflection handles need not have a runtime representation;
  representability is checked at runtime use.
- Arithmetic Error values and explicit Error-pattern inspection work in comptime
  functions. `try`/`catch` handles computational errors, and `!!` bypasses a local
  handler and propagates to the caller's lexical handler. Lazy `??` and `?!` follow
  their runtime selection rules; `!!` propagation bypasses fallback selection.
  **Current implementation limitation:** constructed Error payloads and the
  complete cross-phase operational contract are unsupported. Unhandled Error at a
  mandatory evaluation root is a compile error.
  Static phase/effect violations cannot be recovered by catch or hidden in dead code.
- !! requires a callable in the current execution context. A comptime initializer
  nested lexically in a runtime function does not provide a comptime callable;
  its root cannot return Error from that runtime function during compilation.
- **Implemented contract:** runtime filesystem, processes, network, clock/sleep,
  entropy/random, and environment effects are forbidden in comptime v1.
  Compiler-aware declared build inputs are a separate effect category, not general
  runtime I/O authority.

Cross-phase references to comptime-only functions are rejected before they can be
stored or passed through aliases, callbacks, arrays, or record fields. Runtime
function values and synchronous closures are implemented with positional indirect
calls. Captures are explicit. `[name]` copies the value at creation, including a
shared reference when the value is an array, record, struct, or function; `[var
name]` shares a mutable local through a cell. A copied capture may hold a shared
reference value; its binding is read-only, while mutations through other writable
aliases remain visible. Nested captures are explicit, and forwarding a mutable
capture requires a mutable capture in every enclosing closure. Capture bodies are
checked for read-only violations even when the closure is not called. Mutation
effects on enclosing parameters and globals are conservatively checked
when the closure is created. A shared mutable capture cannot be rebound to a
reference graph containing read-only access, even if the closure is never called.
**Current implementation limitation:** possible closure writes to captured graphs
and globals are joined into the surrounding analysis at creation, including writes
on early-return paths; this can reject a safe mutation even when the closure is
never called. Closure parameter and result types must be explicit. Named function
values require fully annotated, synchronous, non-generic signatures without
defaults. Async and comptime closures and implicit capture remain unsupported.
Callback calls retain the VM's call/error boundary; the JIT roots captured values
and resumes at dynamic callback dispatch or the first unsupported operation.
Closure captures are traced
by the regular cycle collector. Until callable effect types exist, indirect calls
conservatively treat reference arguments as potentially mutated and reference
results as read-only; `.clone()` can produce an independent writable copy when
supported. Reference-like results obtained through `await` are likewise treated
as read-only until task result aliasing is represented precisely. Objects that
may be mutated by an async task conservatively retain that possibility even if
the task is not started or has already completed. Storing read-only references
into such objects is rejected. Compiler quota exhaustion must be distinguished
from a program's computational `ResourceLimit`; **the evaluator's precise quota
contract is an open design question.**

**Current implementation behavior:** global initializers execute before `main`,
including function/native calls; ordinary `const` initialization happens at
runtime. **Open design question:** whether to guarantee that user runtime
initializers cannot run before `main`.

## Planned: comptime value parameters and canonical specialization

Runtime functions support inferred compile-time type parameters. A declaration such
as `fn identity[T: type](value: T)` remains a runtime function; `T` is
inferred from static argument types without evaluating runtime expressions and is
erased from the runtime ABI. Parameters must precede ordinary runtime parameters.
Ambiguous binding/inference diagnoses rather than choosing an arbitrary solution or
substituting dynamic typing. **Planned feature:** compile-time value parameters are
listed in the roadmap. A runtime integer's current value does not infer one today.

**Planned feature:** canonical specialization identity must use compiler structural
identity rather than user equality, runtime addresses, hash iteration order, or
`RefCell` identity. Cache correctness includes semantic revisions,
compiler/configuration, transitive evaluation, type/layout, visibility/negative
lookup, reflection, and generation dependencies. A hash accelerates lookup;
canonical values still resolve collisions. Evaluation cycles and expanding
specialization chains need diagnostics and resource bounds. Reuse and deterministic
emission are required; persistent fine-grained caches can follow a conservative
correctness boundary.

TypeValue uses semantic type identity, including package/module/nominal declaration
and generic struct specialization arguments, not display names or field shape.
**Open design questions:** inference from result context, float value
specialization keys, compile-time availability of ordinary runtime `const`, and
aggregate materialization remain unsettled.
Suggested internal data structures and cache encodings are implementation proposals,
not finalized public syntax or guarantees.

## Implemented: declared build inputs

The `build` namespace separates declared compilation inputs from runtime
filesystem effects. It requires `@!include("std") use build;` and is comptime-only:

| API | Normal result | Missing file | Other computational failures |
| --- | --- | --- | --- |
| build::include_str(path) | str | Error | Read/UTF-8 Error |
| build::include_bytes(path) | bytes | Error | Read Error; no text decoding |
| build::try_include_str(path) | str? | nil | Read/UTF-8 Error |
| build::try_include_bytes(path) | bytes? | nil | Read Error; no text decoding |

Optional means absence only. An existing empty input is a value; permission denied,
a directory, or invalid UTF-8 does not become nil. Ordinary comptime Error handling
may recover computational failures; forbidden static effects are not catchable.

Paths must be comptime-known. The compiler must register dependency identity/content
hash matching the exact bytes supplied to evaluation. Optional absence is also a
dependency state: creation/deletion invalidates dependent results. Mtime/size alone
cannot establish reuse. Source/compiler/configuration and transitive specialization
inputs continue to participate; unchanged independent queries should become reusable
when incremental infrastructure exists. A changed required input failure must never
launch a stale successful artifact.

Typed comptime may parse/transform input. Runtime use checks representability and
materializes the resulting data into `.cogb`; evaluator heap serialization is not the
contract. The artifact contains neither build input handles nor runtime include
imports or synthesized filesystem calls. It runs after sources/inputs are removed,
without runtime filesystem permissions unless explicit independent runtime I/O exists.

Binary inputs become fresh runtime byte-buffer initializers backed by an embedded
compiler constant and a checked allocation intrinsic. No runtime file read is
synthesized. **Planned feature:** materialization of array, tuple, and enum values
is listed in the roadmap. How to freeze aggregates and handle cycles remains open.

Project/directory mode resolves input paths from the discovered package root, even
when invoked in a subdirectory. Explicit source-file mode captures the invocation
CWD. Dependency modules use their own package root. Absolute paths and escaping
parent/symlink traversals are static errors and cannot be caught. A pinned directory
capability contains file access. Inputs must be regular files; each read is limited
to 1,000,000 bytes, all reads to 16 MiB and 4096 dependency identities. Compiler
budget failures are diagnostics. Read and UTF-8 errors remain catchable comptime
Errors; only unhandled mandatory-root errors prevent compilation.

Normalized paths, content hashes and absence states are persisted under target in
cache dependency records, separate from package resolution in cog.lock. Runtime FS
retains process authority. KDL paths remain relative to their manifest; explicit
package inclusion paths remain relative to compiler CWD.

Contracts build_01..10 are active. Additional tests cover subdirectory/file modes,
dependency bases, absolute/parent/symlink escape, cache failure and runtime FS scope.

## Implemented: comptime type parameters and traits

Runtime functions declare inferred type parameters with `[T: type]`, for
example `fn first[T: type](values: T[]) -> T`. A type parameter may have
trait bounds after `+`, such as `[T: type + Eq[T] + Ord]`. Argument types
infer parameters recursively through arrays and tuples; incompatible repeated
inferences and uninferable parameters are diagnostics. The compiler creates
deterministic per-compilation specializations, checks each body with concrete
annotations, and rejects more than 256 instances. Explicit arguments use
`first[int](values)` or `Box[int](value)` and must supply the full parameter list.
Result-only inference for ordinary generic functions and generic `@comptime fn`s
remain unsupported. Type-associated generic functions can infer from a direct
declared result context. Generic extensions use `extend[T: type] Box[T] { ... }`
or, with a trait or in the standard library, `extend[T: type] T[] { ... }`;
extension and method type parameters are inferred
from the receiver and arguments, then specialized with the same per-compilation
limit as generic functions.

Structs declare compile-time type parameters in the declaration header, for
example `struct Box[T: type] { value: T }`. Constructor arguments infer
the parameters using the same recursive type matching as generic functions.
Type annotations apply arguments with `Box[int]` and can nest, such as
`Box[Box[int]]`. The compiler specializes each concrete struct once, substitutes
its field types, and checks field reads, writes, constructor arguments, function
parameters, and trait bounds against the concrete types. Struct and function
specializations share the 256-instance compilation limit. Struct type parameters
cannot be inferred when no supplied constructor argument constrains them.

Traits declare type parameters as compile-time parameters, for example
`trait Convert[To: type]`. `extend Type with Trait[Arguments] { ... }`
binds concrete type values and substitutes them into method signatures. A
`@comptime extend` may implement a trait for a compile-time-resolved target type.
Implementations are checked for duplicates, required methods, parameter names and
types, and result types. Function bounds can refer to other inferred type
parameters. Targets may be generic, such as `extend[T: type] Box[T] with Show`.
Implementations of one trait must not overlap, bounds do not make overlaps
distinct, and a concrete target takes one concrete implementation of a trait.
`Self` names the implementing type. Bounds are checked at specialization sites.
There is no runtime trait object or dynamic dispatch.

A trait implementation is allowed only in the module that declares the trait or
the module that declares the target's struct or enum, identified by canonical
package and module identity. Built-in, array, tuple, and function types have no
declaring module, so only the trait's module may implement a trait for them. An
implementation is therefore loaded whenever its trait and type are used together,
and an unrelated import cannot add one. Overlap checks cover both modules.

A call through a bound dispatches to the implementation that proved the bound,
never by method name alone. The compiler selects it from the bounds declared by
the receiver's type parameter, keeps the choice (with its trait arguments) through
specialization, and calls that method directly; mutation effects, `await`, and
JIT or WASI lowering see the same callee. Inherent methods, methods of other
traits, and imports cannot redirect it. A method declared by two bounds is
ambiguous, except that the standard `Eq` and `Hashable` bounds accept one
equivalent concrete `equals`. Struct equality and user-defined iteration resolve
through the standard trait implementations in the same way. Calls on receivers
that are not a bare (optionally nilable) type parameter resolve by name on the
specialized type.

The `clone`, `eq`, and `ord` standard modules provide core traits. `Clone` of
arrays and tuples is intrinsic and [composes](#implemented-composed-and-derived-clone)
the implementations of their parts.

The `iter` module defines `IntoIterator[Iter, Item]` and `Iterator[Item]` for
statically dispatched user-defined `for` iteration. Implementations may target
concrete or generic types. The loop needs a statically known collection type or a
type parameter bounded by `IntoIterator`; it calls the trait implementations'
methods, never other methods of the same name. Zip clauses evaluate
each source and call its `into_iter()` from left to right before advancing to the
next clause. Iterator-method Errors propagate through the loop's normal lexical
error handling when the method uses `!!`. Array, string, and dynamic iteration
keep their built-in paths.

## Implemented: source package inclusion and extensions

The package entry point supports `@!include("alias")` for the built-in standard
library and aliases declared in `dependencies.kdl`. The included dependency
contributes modules to the compile-time source graph; their executable code
remains runtime code. `use module from package as alias;`
selects a provider explicitly. A plain module import resolves only when there is
one provider; duplicate providers produce an ambiguity diagnostic. `std` selects
the embedded standard library after `@!include("std")`. Lock data uses the
existing `cog.lock` format.

`extend NamedType { ... }` declares inherent methods for a struct or enum.
Methods with a first `self` parameter are instance methods; methods without one
are type-associated functions called as `Type::method(...)`. Generic associated
functions infer type parameters from arguments or a direct declared result context.
An inherent extension is allowed only in the module that declares its struct or
enum, by canonical package and module identity; only the standard library declares
inherent methods of built-in types. Another module cannot add or override a type's
methods, so an import cannot change which inherent method exists.
`@comptime extend TypeValue { ... }` resolves a compile-time type binding. The same
placement rules apply to the resolved type, and it may implement a trait for
primitive, array, or tuple types. Ordinary `fn` methods are statically dispatched by
receiver type and lower as runtime functions. Compile-time type parameters and
trait bounds are described above.

Compile-time method calls are unsupported today; their status is not scheduled.
**Planned feature:** controlled typed generation from comptime functions is on the
roadmap. `@comptime extend` registers runtime methods and does not make them
callable during compile-time evaluation.

The metaprogramming direction is typed values/specialization, read-only reflection,
then controlled typed implementation generation with semantic identities, hygiene,
source/request origins, conflict checks, and ordinary checking/lowering. Generation
must not be a hidden phase escape. Specific reflection/generator capabilities and
trusted registration mechanisms are proposals awaiting implementation decisions.
Separate token macros, derive/decorators, arbitrary AST rewriting, and text emission
are not current prerequisites.

**Open design questions:** move-style captures, mutable closure receivers, closure
equality, and a closure-specific resource quota. Reference-valued and nested captures
use the ordinary value, cell, and cycle-collection rules. Raw-string
delimiters/extended escapes, additional collection mutation protocols, and the
existing when-var redesign also remain open.
