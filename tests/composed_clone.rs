//! The compiler composes `.clone()` for arrays and tuples over `Clone`
//! implementations and primitives, and derives it for structs on request.
use cog::runtime::{RuntimeContext, VmCapabilities};
use cog::{bytecode, frontend, interpreter, project};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn execute(program: &cog::backend::CompiledProgram, jit: bool) -> Result<String, String> {
    let program = bytecode::decode(&bytecode::encode(program).unwrap()).unwrap();
    let mut output = Vec::new();
    let mut context = RuntimeContext::new(&mut output, VmCapabilities::default());
    context.configure_jit(jit, None, false);
    let result = interpreter::run_with_context(&program, &mut context).map(|_| ());
    drop(context);
    let output = String::from_utf8(output).unwrap();
    match result {
        Ok(()) => Ok(output),
        Err(error) => Err(format!("{error:?}\n{output}")),
    }
}

fn compile(source: &str) -> Result<cog::backend::CompiledProgram, String> {
    project::compile_source("clones.cog", &format!("@!include(\"std\")\n{source}"))
}

/// Runs the encoded program in the VM and with the JIT enabled.
fn run(source: &str) -> String {
    let program = compile(source).unwrap_or_else(|error| panic!("{error}"));
    let output = execute(&program, false).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        execute(&program, true).unwrap_or_else(|error| panic!("{error}")),
        output,
        "JIT output differs"
    );
    output
}

fn rejects(source: &str) -> String {
    compile(source).expect_err("the program must be rejected")
}

#[track_caller]
fn assert_rejects(source: &str, expected: &[&str]) {
    let error = rejects(source);
    for part in expected {
        assert!(error.contains(part), "missing {part:?} in:\n{error}");
    }
}

struct Directory(PathBuf);

impl Directory {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "cog-clone-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        for (name, text) in files {
            std::fs::write(root.join(name), text).unwrap();
        }
        Self(root)
    }

    fn compile(&self) -> Result<cog::backend::CompiledProgram, String> {
        let loaded =
            project::load(&self.0, None, false).map_err(|errors| frontend::render(&errors))?;
        project::compile(loaded.program, loaded.diagnostics, &loaded.names)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A leaf that reports every call and returns a recognizably new value.
const TRACED: &str = r#"
    use io;
    use clone::Clone;
    struct P { x: int }
    extend P with Clone {
        fn clone(self) -> P { io::println(self.x)!!; P(self.x + 100) }
    }
"#;

#[test]
fn leaves_are_copied_left_to_right_depth_first_once_per_occurrence() {
    let output = run(&format!(
        r#"{TRACED}
        fn main() {{
            const one = P(9);
            const source = [(P(1), [P(2)]), (P(3), [one, one])];
            io::println(source.clone())!!;
            io::println(source)!!;
        }}"#
    ));
    assert_eq!(
        output,
        "1\n2\n3\n9\n9\n\
         [[{x: 101}, [{x: 102}]], [{x: 103}, [{x: 109}, {x: 109}]]]\n\
         [[{x: 1}, [{x: 2}]], [{x: 3}, [{x: 9}, {x: 9}]]]\n"
    );
}

#[test]
fn a_shared_container_is_copied_once_and_stays_shared() {
    let output = run(&format!(
        r#"{TRACED}
        fn main() {{
            const shared = [P(7)];
            const numbers = [1];
            var copy = ([shared, shared], (numbers, numbers)).clone();
            copy.0[0].append(P(0));
            copy.1.0.append(2);
            io::println(copy)!!;
            io::println(shared)!!;
            io::println(numbers)!!;
        }}"#
    ));
    assert_eq!(
        output,
        "7\n\
         [[[{x: 107}, {x: 0}], [{x: 107}, {x: 0}]], [[1, 2], [1, 2]]]\n\
         [{x: 7}]\n[1]\n"
    );
}

#[test]
fn leaves_run_after_the_traversal_and_may_modify_the_source() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct P { x: int }
        var source: P[] = [];
        var nested: P[][] = [];
        extend P with Clone {
            fn clone(self) -> P {
                source.append(P(0));
                nested.append([]);
                P(self.x + 1)
            }
        }
        fn main() {
            source.append(P(1));
            source.append(P(2));
            nested.append(source);
            const copy = nested.clone();
            io::println(copy)!!;
            io::println(source)!!;
            io::println(nested.len())!!;
        }
        "#);
    assert_eq!(
        output,
        "[[{x: 2}, {x: 3}]]\n[{x: 1}, {x: 2}, {x: 0}, {x: 0}]\n3\n"
    );
}

#[test]
fn nil_and_existing_errors_are_kept_without_a_call() {
    let output = run(&format!(
        r#"{TRACED}
        use err::Error;
        fn broken() -> P {{ Error::InvalidArgument("broken") }}
        fn main() {{
            const maybe: P?[] = [P(1), nil, P(2)];
            io::println(maybe.clone())!!;
            const rows: P[]?[] = [nil, [P(3)]];
            io::println(rows.clone())!!;
            const failed = [P(4), broken()];
            const copy = failed.clone();
            io::println(copy.len())!!;
            io::println(copy[1].error_kind())!!;
        }}"#
    ));
    assert_eq!(
        output,
        "1\n2\n[{x: 101}, nil, {x: 102}]\n3\n[nil, [{x: 103}]]\n4\n2\nInvalidArgument\n"
    );
}

#[test]
fn an_error_returned_by_a_leaf_stays_in_its_position() {
    let output = run(r#"
        use io;
        use clone::Clone;
        use err::Error;
        struct P { x: int }
        extend P with Clone {
            fn clone(self) -> P {
                io::println(self.x)!!;
                if self.x == 2 { Error::InvalidArgument("two") } else { P(self.x) }
            }
        }
        struct Pair { left: P, right: P }
        extend Pair with Clone;
        fn main() {
            const copy = [(P(1), P(2)), (P(3), P(4))].clone();
            io::println(copy[0].1.error_kind())!!;
            io::println(copy[1].1.x)!!;
            const pair = Pair(P(2), P(5)).clone();
            io::println(pair.left.error_kind())!!;
            io::println(pair.right.x)!!;
        }
        "#);
    assert_eq!(
        output,
        "1\n2\n3\n4\nInvalidArgument\n4\n2\n5\nInvalidArgument\n5\n"
    );
}

#[test]
fn propagation_inside_a_leaf_discards_the_partial_copy() {
    let output = run(r#"
        use io;
        use clone::Clone;
        use err;
        use err::Error;
        struct P { x: int }
        fn check(x: int) -> int {
            if x == 2 { Error::InvalidArgument("two") } else { x }
        }
        extend P with Clone {
            fn clone(self) -> P { io::println(check(self.x)!!)!!; P(self.x) }
        }
        struct Pair { left: P, right: P }
        extend Pair with Clone;
        fn copy(items: P[]) -> P[] {
            defer { io::println("cleanup")!!; }
            const copied = items.clone();
            io::println("unreachable")!!;
            copied
        }
        fn main() {
            const items = [P(1), P(2), P(3)];
            io::println(copy(items).error_kind())!!;
            try {
                const copied = items.clone();
                io::println("unreachable")!!;
            } catch(error) {
                io::println(err::kind(error))!!;
            }
            const recovered: P[] = items.clone() ?! [P(0)];
            io::println(recovered)!!;
            match items.clone() {
                Error => io::println("matched")!!,
                _ => io::println("unreachable")!!,
            }
            try {
                const pair = Pair(P(1), P(2)).clone();
                io::println("unreachable")!!;
            } catch(error) {
                io::println(err::kind(error))!!;
            }
            const direct = P(2).clone() ?! P(8);
            io::println(direct)!!;
        }
        "#);
    assert_eq!(
        output,
        "1\ncleanup\nInvalidArgument\n\
         1\nInvalidArgument\n\
         1\n[{x: 0}]\n\
         1\nmatched\n\
         1\nInvalidArgument\n\
         {x: 8}\n"
    );
}

#[test]
fn trait_bounds_compose_the_clone_of_every_shape() {
    let output = run(r#"
        use io;
        use clone;
        use clone::Clone;
        struct P { x: int }
        extend P with Clone { fn clone(self) -> P { P(self.x + 1) } }
        struct Box[T: type] { value: T }
        extend[T: type + Clone] Box[T] with Clone {
            fn clone(self) -> Box[T] { Box(self.value.clone()) }
        }
        extend Box[int] { fn len(self) -> int { 0 } }
        enum Side { Left, Right }
        extend Side with Clone { fn clone(self) -> Side { Side::Right() } }
        fn dup[T: type + Clone](value: T) -> T { value.clone() }
        fn dups[T: type + Clone](values: T[]) -> T[] { values.clone() }
        fn paired[T: type + Clone](value: T) -> (T, T) { (value, value).clone() }
        fn main() {
            io::println(dup([P(1)]))!!;
            io::println(dup((P(1), 5, "s")))!!;
            var maybe: P? = P(2);
            io::println(dup(maybe))!!;
            maybe = nil;
            io::println(dup(maybe))!!;
            const number: int? = nil;
            io::println(dup(number))!!;
            io::println(dups([Box([P(3)])]))!!;
            io::println(dups([(Box(1), [Box("a")])]))!!;
            io::println(paired(P(4)))!!;
            io::println(clone::value([[P(5)]]))!!;
            const sides: Side[] = [Side::Left()];
            match dup(sides)[0] {
                Side::Left => io::println("left")!!,
                Side::Right => io::println("right")!!,
            }
            // An array literal of one variant is cloned by its enum.
            match [Side::Left()].clone()[0] {
                Side::Left => io::println("left")!!,
                Side::Right => io::println("right")!!,
            }
        }
        "#);
    assert_eq!(
        output,
        "[{x: 2}]\n[{x: 2}, 5, s]\n{x: 3}\nnil\nnil\n\
         [{value: [{x: 4}]}]\n[[{value: 1}, [{value: a}]]]\n[{x: 5}, {x: 5}]\n\
         [[{x: 6}]]\nright\nright\n"
    );
}

#[test]
fn composed_clones_call_the_clone_implementation_not_a_method_of_that_name() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct Box[T: type] { value: T }
        extend[T: type] Box[T] with Clone {
            fn clone(self) -> Box[T] { io::println("trait")!!; Box(self.value) }
        }
        extend Box[int] { fn clone(self) -> int { 0 } }
        struct Holder { item: Box[int] }
        extend Holder with Clone;
        fn main() {
            io::println([Box(1)].clone())!!;
            io::println(Holder(Box(2)).clone())!!;
            io::println(Box(3).clone())!!;
        }
        "#);
    assert_eq!(
        output,
        "trait\n[{value: 1}]\ntrait\n{item: {value: 2}}\n0\n"
    );
}

#[test]
fn bigint_leaves_are_copied() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct Total { value: bigint, history: bigint[] }
        extend Total with Clone;
        fn dup[T: type + Clone](value: T) -> T { value.clone() }
        fn main() {
            const big: bigint = 92233720368547758070;
            const values = [big, big];
            io::println(values.clone())!!;
            io::println(dup((big, 1)))!!;
            io::println(Total(big, values).clone().history)!!;
        }
        "#);
    assert_eq!(
        output,
        "[92233720368547758070, 92233720368547758070]\n\
         [92233720368547758070, 1]\n\
         [92233720368547758070, 92233720368547758070]\n"
    );
}

#[test]
fn derived_clones_copy_every_field_with_one_traversal() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct Id { value: int }
        extend Id with Clone { fn clone(self) -> Id { Id(self.value + 1000) } }
        enum Kind { Leaf, Branch(depth: int) }
        extend Kind with Clone { fn clone(self) -> Kind { Kind::Branch(1) } }
        struct Node {
            name: str,
            id: Id,
            items: int[],
            again: int[],
            next: Node?,
            kind: Kind,
            pair: (Id, int?),
        }
        extend Node with Clone;
        struct Point(int, int[]);
        extend Point with Clone;
        struct Empty {}
        extend Empty with Clone;
        fn main() {
            const items = [1];
            const tail = Node("tail", Id(2), items, [], nil, Kind::Leaf(), (Id(3), nil));
            const head = Node("head", Id(1), items, items, tail, Kind::Leaf(), (Id(4), 5));
            var copy = head.clone();
            copy.items.append(2);
            io::println(copy.again)!!;
            io::println(head.items)!!;
            io::println(copy.id.value + copy.pair.0.value)!!;
            const next = copy.next;
            if next != nil {
                io::println(next.id.value)!!;
                io::println(next.items)!!;
            }
            match copy.kind {
                Kind::Leaf => io::println("leaf")!!,
                Kind::Branch(depth) => io::println(depth)!!,
            }
            var point = Point(1, [2]).clone();
            point.1.append(3);
            io::println(point.1)!!;
            io::println(Empty().clone())!!;
        }
        "#);
    assert_eq!(output, "[1, 2]\n[1]\n2005\n1002\n[1]\n1\n[2, 3]\n{}\n");
}

#[test]
fn derived_clones_of_generic_structs_follow_their_bounds() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct P { x: int }
        extend P with Clone { fn clone(self) -> P { P(self.x + 1) } }
        struct Tree[T: type] { value: T, children: Tree[T][] }
        extend[T: type + Clone] Tree[T] with Clone;
        struct Tagged[T: type] { count: int }
        extend[T: type] Tagged[T] with Clone;
        struct Wrapper { value: Tree[int] }
        extend Wrapper with Clone;
        fn dup[T: type + Clone](value: T) -> T { value.clone() }
        fn main() {
            const tree = Tree(P(1), [Tree(P(2), [])]);
            io::println(tree.clone())!!;
            io::println(dup([tree]))!!;
            const tagged = Tagged[bytes](1);
            io::println(dup(tagged))!!;
            var wrapper = Wrapper(Tree(3, [])).clone();
            wrapper.value.children.append(Tree(4, []));
            io::println(wrapper)!!;
        }
        "#);
    assert_eq!(
        output,
        "{children: [{children: [], value: {x: 3}}], value: {x: 2}}\n\
         [{children: [{children: [], value: {x: 3}}], value: {x: 2}}]\n\
         {count: 1}\n\
         {value: {children: [{children: [], value: 4}], value: 3}}\n"
    );
}

#[test]
fn derived_clones_see_private_fields_across_modules() {
    const MODEL: &str = r#"
        use clone::Clone;
        public struct Account { owner: str, private history: int[] }
        extend Account with Clone;
        public fn open() -> Account { Account("ada", [1]) }
        public fn entries(account: Account) -> int[] { account.history }
    "#;
    let main = "@!include(\"std\")\nuse io; use model; use clone::Clone;\n\
        fn main() { const copies = [model::open()].clone();\n\
        io::println(model::entries(copies[0]))!!; }";
    let project = Directory::new(&[("model.cog", MODEL), ("main.cog", main)]);
    let program = project.compile().unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(execute(&program, false).unwrap(), "[1]\n");
}

#[test]
fn composed_clones_run_in_hot_loops_and_tasks() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct P { x: int }
        extend P with Clone { fn clone(self) -> P { P(self.x + 1) } }
        struct Q { p: P, values: int[] }
        extend Q with Clone;
        fn total(rounds: int) -> int {
            const source = [(Q(P(1), [2]), P(3))];
            var index = 0;
            var sum = 0;
            while index < rounds {
                const copy = source.clone();
                sum += copy[0].0.p.x + copy[0].0.values[0] + copy[0].1.x;
                index += 1;
            }
            sum
        }
        @async fn later() -> int { [P(5)].clone()[0].x }
        @async fn main() {
            io::println(total(6000))!!;
            io::println((await later())!!)!!;
        }
        "#);
    assert_eq!(output, "48000\n6\n");
}

#[test]
fn a_cycle_through_leaves_ends_at_the_call_limit() {
    let program = compile(
        r#"
        use clone::Clone;
        struct Node { next: Node?, items: Node[] }
        extend Node with Clone;
        fn main() {
            var node = Node(nil, []);
            node.items.append(node);
            const copy = node.clone();
        }
        "#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let program = bytecode::decode(&bytecode::encode(&program).unwrap()).unwrap();
    for jit in [false, true] {
        let mut output = Vec::new();
        let mut context = RuntimeContext::new(&mut output, VmCapabilities::default());
        context.configure_jit(jit, None, false);
        context.limits.max_call_frames = Some(200);
        let error = interpreter::run_with_context(&program, &mut context)
            .expect_err("the recursion must be bounded");
        let error = format!("{error:?}");
        assert!(error.contains("call stack"), "{error}");
    }
}

#[test]
fn clone_cannot_make_a_leaf_that_returns_itself_independent() {
    let aliasing = r#"
        use clone::Clone;
        struct P { items: int[] }
        extend P with Clone { fn clone(self) -> P { self } }
        struct Box[T: type] { items: T[] }
        extend[T: type] Box[T] with Clone { fn clone(self) -> Box[T] { self } }
        struct Holder { item: P }
        extend Holder with Clone;
    "#;
    for main in [
        "const a = [P([1])]; var b = a.clone(); b[0].items.append(2);",
        "const a = (P([1]), 2); var b = a.clone(); b.0.items.append(2);",
        "const a = [Box([1])]; var b = a.clone(); b[0].items.append(2);",
        "const a = Holder(P([1])); var b = a.clone(); b.item.items.append(2);",
    ] {
        assert_rejects(
            &format!("{aliasing} fn main() {{ {main} }}"),
            &["cannot mutate through const/read-only access from `a`"],
        );
    }
    assert_rejects(
        &format!(
            "{aliasing} fn copy[T: type + Clone](v: T) -> T {{ v.clone() }}\n\
             fn main() {{ const a = [P([1])]; var b = copy(a); b[0].items.append(2); }}"
        ),
        &["cannot mutate through const/read-only access from `a`"],
    );
    // The containers themselves are new.
    run(&format!(
        "{aliasing} fn main() {{ const a = [P([1])]; var b = a.clone(); b.append(P([2])); }}"
    ));
}

#[test]
fn leaves_returning_new_values_make_the_copy_writable() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct P { items: int[] }
        extend P with Clone { fn clone(self) -> P { P(self.items.clone()) } }
        struct Holder { item: P, items: int[][] }
        extend Holder with Clone;
        fn main() {
            const a = [P([1])];
            var b = a.clone();
            b[0].items.append(2);
            const holder = Holder(P([3]), [[4]]);
            var copy = holder.clone();
            copy.item.items.append(5);
            copy.items[0].append(6);
            io::println(a)!!;
            io::println(b)!!;
            io::println(holder)!!;
            io::println(copy)!!;
        }
        "#);
    assert_eq!(
        output,
        "[{items: [1]}]\n[{items: [1, 2]}]\n\
         {item: {items: [3]}, items: [[4]]}\n\
         {item: {items: [3, 5]}, items: [[4, 6]]}\n"
    );
}

#[test]
fn leaf_mutations_of_globals_are_effects_of_the_composed_clone() {
    assert_rejects(
        r#"
        use clone::Clone;
        var shared: int[] = [];
        struct P { x: int }
        extend P with Clone { fn clone(self) -> P { shared = [self.x]; self } }
        const FROZEN = [1];
        struct Q { x: int }
        extend Q with Clone { fn clone(self) -> Q { FROZEN.append(1); self } }
        fn main() { const copy = [Q(1)].clone(); }
        "#,
        &["cannot mutate through const/read-only access"],
    );
}

#[test]
fn arrays_and_tuples_reject_user_clone_implementations() {
    for implementation in [
        "extend[T: type] T[] with Clone { fn clone(self) -> T[] { self } }",
        "extend[T: type + Clone] T[] with Clone { fn clone(self) -> T[] { self } }",
        "extend int[] with Clone { fn clone(self) -> int[] { self } }",
        "extend int[]? with Clone { fn clone(self) -> int[]? { self } }",
        "extend (int, str) with Clone { fn clone(self) -> (int, str) { self } }",
        "extend int[] with Clone;",
        "extend (int, int) with Clone {}",
        "@comptime const Row: type = int[]; extend Row with Clone { fn clone(self) -> Row { self } }",
    ] {
        let error = rejects(&format!(
            "use clone::Clone; {implementation} fn main() {{}}"
        ));
        assert!(
            error.contains("`Clone` cannot be implemented for"),
            "{implementation}: {error}"
        );
        assert!(
            error.contains("implement `clone::Clone` for the element types"),
            "{implementation}: {error}"
        );
    }
}

#[test]
fn other_traits_cannot_declare_clone_for_arrays_or_tuples() {
    let declarations = r#"
        trait Duplicate { fn clone(self) -> Self; fn tag(self) -> int; }
        @comptime fn same(value: type) -> type { value }
        @comptime const Row: type = int[];
        @comptime const Pair: type = (int, str);
        @comptime const Computed: type = same(int[]);
    "#;
    for (head, target) in [
        ("extend[T: type] T[]", "T[]"),
        ("extend[T: type] T[]?", "T[]?"),
        ("extend int[]", "int[]"),
        ("extend int[]?", "int[]?"),
        ("extend (int, str)", "(int, str)"),
        ("extend (int, str)?", "(int, str)?"),
        ("extend[T: type] (T, int)", "(T, int)"),
        ("extend Row", "Row"),
        ("extend Pair?", "Pair?"),
        ("@comptime extend Computed", "int[]"),
    ] {
        let error = rejects(&format!(
            "{declarations}\n{head} with Duplicate {{\n\
             fn clone(self) -> {target} {{ self }}\n\
             fn tag(self) -> int {{ 0 }}\n}}\nfn main() {{}}"
        ));
        for part in [
            "the method name `clone` is reserved on",
            "the compiler clones arrays and tuples element by element",
            "rename the method",
        ] {
            assert!(
                error.contains(part),
                "{head}: missing {part:?} in:\n{error}"
            );
        }
        assert_eq!(error.matches("error[").count(), 1, "{head}:\n{error}");
    }
}

#[test]
fn inherent_and_associated_functions_named_clone_are_reserved_too() {
    for declaration in [
        "extend[T: type] T[] { fn clone(self) -> T[] { self } }",
        "extend[T: type] T[] { fn clone() -> int { 0 } }",
        "@comptime const Row: type = int[]; @comptime extend Row { fn clone(self) -> int { 0 } }",
        "@comptime extend (int, int) { fn clone(self) -> int { 0 } }",
    ] {
        let error = rejects(&format!("{declaration} fn main() {{}}"));
        assert!(
            error.contains("the method name `clone` is reserved on"),
            "{declaration}:\n{error}"
        );
        assert_eq!(
            error.matches("error[").count(),
            1,
            "{declaration}:\n{error}"
        );
    }
}

#[test]
fn a_trait_module_cannot_replace_the_clone_of_every_array() {
    const MODEL: &str = r#"
        public trait Duplicate { fn clone(self) -> Self; }
        extend[T: type] T[] with Duplicate { fn clone(self) -> T[] { self } }
    "#;
    let main = "@!include(\"std\")\nuse model;\n\
        fn main() { const a = [1]; var b = a.clone(); b.append(2); }";
    let project = Directory::new(&[("model.cog", MODEL), ("main.cog", main)]);
    let error = project.compile().expect_err("a replaced array clone");
    assert!(
        error.contains("the method name `clone` is reserved on `T[]`"),
        "{error}"
    );
}

#[test]
fn the_name_stays_free_on_other_types_and_arrays_keep_other_methods() {
    let output = run(r#"
        use io;
        trait Duplicate { fn clone(self) -> int; }
        trait Count { fn count(self) -> int; }
        struct Rows { items: int[] }
        extend Rows with Duplicate { fn clone(self) -> int { 7 } }
        extend int[] with Count { fn count(self) -> int { self.len() } }
        fn duplicate[T: type + Duplicate](value: T) -> int { value.clone() }
        fn main() {
            io::println(duplicate(Rows([])))!!;
            io::println([1, 2].count())!!;
            io::println([1, 2].clone())!!;
        }
        "#);
    assert_eq!(output, "7\n2\n[1, 2]\n");
}

#[test]
fn a_container_shared_between_two_traversals_is_copied_by_each() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct Holder { items: int[] }
        extend Holder with Clone;
        fn main() {
            const shared = [1];
            var copy = (shared, Holder(shared), Holder(shared)).clone();
            copy.0.append(2);
            copy.1.items.append(3);
            io::println(copy)!!;
        }
        "#);
    assert_eq!(output, "[[1, 2], {items: [1, 3]}, {items: [1]}]\n");
}

#[test]
fn missing_leaf_implementations_are_reported_with_help() {
    let declarations = "use clone::Clone; struct P { x: int } enum E { A }";
    assert_rejects(
        &format!("{declarations} fn main() {{ const a = P(1).clone(); }}"),
        &["unknown method `clone()`", "extend P with Clone;"],
    );
    assert_rejects(
        &format!("{declarations} fn main() {{ const a = [(P(1), 2)].clone(); }}"),
        &[
            "cannot clone",
            "`P` does not implement `Clone`",
            "extend P with Clone;",
        ],
    );
    assert_rejects(
        &format!("{declarations} fn main() {{ const a = [E::A()].clone(); }}"),
        &[
            "`E` does not implement `Clone`",
            "implement `clone::Clone` for `E`",
        ],
    );
    assert_rejects(
        &format!(
            "{declarations} fn dup[T: type + Clone](v: T) -> T {{ v.clone() }}\n\
             fn main() {{ const a = dup([P(1)]); }}"
        ),
        &["does not implement trait `clone::Clone`"],
    );
    // An inherent method named `clone` proves nothing.
    assert_rejects(
        &format!(
            "{declarations} extend P {{ fn clone(self) -> P {{ self }} }}\n\
             fn main() {{ const a = [P(1)].clone(); }}"
        ),
        &["`P` does not implement `Clone`"],
    );
    assert_rejects(
        &format!("{declarations} fn main() {{ const a = [1].clone(2); }}"),
        &["method `clone()` expects 0 argument(s), got 1"],
    );
}

#[test]
fn only_clone_is_derived_and_only_for_structs() {
    assert_rejects(
        "use eq; struct P { x: int } extend P with eq::Eq[P]; fn main() {}",
        &["cannot be derived", "only `clone::Clone` can be derived"],
    );
    assert_rejects(
        "trait Mark { fn mark(self); } struct P { x: int } extend P with Mark; fn main() {}",
        &["trait `Mark` cannot be derived"],
    );
    assert_rejects(
        "use clone::Clone; enum E { A } extend E with Clone; fn main() {}",
        &[
            "`Clone` can be derived only for structs, not `E`",
            "implement `clone::Clone` for `E`",
        ],
    );
    assert_rejects(
        "use clone::Clone; extend int with Clone; fn main() {}",
        &["only in the module that declares the trait or the type"],
    );
    assert_rejects("struct P { x: int } extend P; fn main() {}", &["expected"]);
}

#[test]
fn every_derived_field_must_be_clone() {
    for (declarations, expected) in [
        (
            "struct Q { x: int } struct P { value: Q } extend P with Clone;",
            &[
                "cannot derive `Clone` for `P`: field `value` of type `Q` does not implement `Clone`",
                "extend Q with Clone;",
            ][..],
        ),
        (
            "struct P { value } extend P with Clone;",
            &["field `value`", "annotate the field"],
        ),
        (
            "struct P { data: bytes } extend P with Clone;",
            &["field `data` of type `bytes`"],
        ),
        (
            "struct P { run: fn(int) -> int } extend P with Clone;",
            &["field `run`"],
        ),
        (
            "struct Q { x: int } struct P { values: (int, Q?)[] } extend P with Clone;",
            &["field `values`", "extend Q with Clone;"],
        ),
        // A generic derive is checked from its bounds, even when unused.
        (
            "struct P[T: type] { value: T } extend[T: type] P[T] with Clone;",
            &["field `value` of type `T`", "add a `+ Clone` bound"],
        ),
        (
            "struct P[T: type] { values: T[] } extend[T: type] P[T] with Clone;",
            &["field `values` of type `T[]`", "add a `+ Clone` bound"],
        ),
    ] {
        assert_rejects(
            &format!("use clone::Clone; {declarations} fn main() {{}}"),
            expected,
        );
    }
    assert_rejects(
        "use clone::Clone; struct P[T: type] { value: T }\n\
         extend[T: type + Clone] P[T] with Clone; struct Q { x: int }\n\
         fn main() { const a = [P(Q(1))].clone(); }",
        &[
            "`Q` does not implement `Clone`",
            "`P[Q]` is `Clone` only when `Q` is",
            "extend Q with Clone;",
        ],
    );
}

#[test]
fn a_derive_belongs_to_the_module_of_the_struct() {
    const MODEL: &str = "public struct Point { x: int }";
    let main = "@!include(\"std\")\nuse model::Point; use clone::Clone;\n\
        extend Point with Clone;\nfn main() {}";
    let project = Directory::new(&[("model.cog", MODEL), ("main.cog", main)]);
    let error = project.compile().expect_err("a foreign derive");
    assert!(
        error.contains(
            "`Clone` can be derived for `Point` only in the module that declares `Point`"
        ),
        "{error}"
    );
}

#[test]
fn a_derived_and_a_written_implementation_overlap() {
    assert_rejects(
        "use clone::Clone; struct P { x: int } extend P with Clone;\n\
         extend P with Clone { fn clone(self) -> P { self } } fn main() {}",
        &["overlapping implementations"],
    );
}

#[test]
fn wasi_reports_a_composed_clone_as_unsupported() {
    let directory = Directory::new(&[]);
    let program = compile(
        "use clone::Clone; struct P { x: int } extend P with Clone;\n\
         fn main() { const copy = [P(1)].clone(); }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    // The backend rejects the bytecode before it needs a WebAssembly toolchain.
    let error = cog::wasm::build_executable(&program, &directory.0.join("clone.wasm")).unwrap_err();
    assert!(error.contains("$vm::clone_collect"), "{error}");
}

#[test]
fn compile_time_code_does_not_run_clone_implementations() {
    assert_rejects(
        "use clone::Clone; struct P { x: int } extend P with Clone;\n\
         @comptime fn copy() -> int { const a = [P(1)].clone(); a[0].x }\n\
         @comptime const A: int = copy(); fn main() {}",
        &["clone()"],
    );
}

/// Types whose clones make every part independent of its source.
const INDEPENDENT: &str = r#"
    use io;
    use clone::Clone;
    struct Q { x: int }
    extend Q with Clone { fn clone(self) -> Q { Q(self.x) } }
    struct R { x: int }
    extend R with Clone { fn clone(self) -> R { R(self.x) } }
    struct Two { a: Q[], b: Q[] }
    extend Two with Clone;
    struct One { items: Q[] }
    extend One with Clone;
    struct Outer { inner: Two, rows: Q[][] }
    extend Outer with Clone;
    struct Stack[T: type] { items: T[], spare: T[] }
    extend[T: type + Clone] Stack[T] with Clone;
"#;

#[test]
fn writes_to_one_part_of_a_composed_copy_do_not_reach_its_other_parts() {
    // Every body stores the read-only `ro` in one part of a copy and writes
    // another part, or the container holding it.
    for body in [
        "var c = [[Q(0)]].clone(); c[0][0] = ro;",
        "var c = [[Q(0)]].clone(); var row = c[0]; row[0] = ro;",
        "var c = [[Q(0)]].clone(); c[0].append(ro);",
        "const source = [[Q(0)]]; var c = source.clone(); c[0][0] = ro; c[0][0] = Q(1);",
        "var c = [[Q(0)]].clone(); c[0][0] = ro; var z = [R(5)]; z[0].x = 99;",
        "var c = [[[Q(0)]]].clone(); c[0][0][0] = ro;",
        "var c = ([Q(0)], [Q(0)]).clone(); c.0[0] = ro; c.1[0].x = 99;",
        "var c = ([Q(0)], [R(0)]).clone(); c.0[0] = ro; c.1[0].x = 99;",
        "var c = ([[Q(0)]], [Q(0)]).clone(); c.0[0][0] = ro; c.1[0].x = 99;",
        "var c = [([Q(0)], [Q(0)])].clone(); c[0].0[0] = ro; c[0].1[0].x = 99;",
        "var c = Two([Q(0)], [Q(0)]).clone(); c.a[0] = ro; c.b[0].x = 99;",
        "const source = Two([Q(0)], [Q(0)]); var c = source.clone(); c.a.append(ro); c.b[0].x = 99;",
        "var c = [One([Q(0)])].clone(); c[0].items[0] = ro;",
        "var c = (One([Q(0)]), One([Q(0)])).clone(); c.0.items[0] = ro; c.1.items[0].x = 99;",
        "var c = (Two([Q(0)], [Q(0)]), [Q(0)]).clone(); c.0.a[0] = ro; c.0.b[0].x = 99; c.1[0].x = 98;",
        "var c = Outer(Two([Q(0)], [Q(0)]), [[Q(0)]]).clone(); c.inner.a[0] = ro; \
         c.inner.b[0].x = 99; c.rows[0][0].x = 98;",
        "var c = Stack([Q(0)], [Q(0)]).clone(); c.items[0] = ro; c.spare[0].x = 99;",
        "for i in 0..2 { var c = [[Q(i)]].clone(); c[0][0] = ro; }",
    ] {
        println!("{body}");
        let output = run(&format!(
            r#"{INDEPENDENT}
            fn attack(ro: Q) {{ {body} }}
            fn main() {{ const v = Q(1); attack(v); io::println(v)!!; }}"#
        ));
        assert_eq!(output, "{x: 1}\n", "{body}");
    }
}

#[test]
fn a_leaf_returning_its_receiver_aliases_only_its_own_position() {
    let output = run(r#"
        use io;
        use clone::Clone;
        struct P { x: int }
        extend P with Clone { fn clone(self) -> P { self } }
        struct Two { a: P[], b: P[] }
        extend Two with Clone;
        fn attack(ro: P) {
            var copy = Two([P(0)], [P(0)]).clone(); copy.a.append(ro); copy.b[0].x = 99;
            var a = [P(0)]; var b = [P(0)]; a.append(P(1)); b.append(P(1));
            var (l, r) = (a, b).clone();
            l.append(ro); r[0].x = 99;
        }
        fn main() { const v = P(1); attack(v); io::println(v)!!; }
        "#);
    assert_eq!(output, "{x: 1}\n");
}

#[test]
fn positions_of_one_traversal_that_share_a_copy_alias_each_other() {
    // In every program the two positions written below hold one container, so
    // the second write would change the read-only `v`.
    let helpers = r#"
        fn pair(x: Q[], y: Q[], ro: Q) { var c = (x, y).clone(); c.0[0] = ro; c.1[0].x = 99; }
        fn fields(t: Two, ro: Q) { var c = t.clone(); c.a[0] = ro; c.b[0].x = 99; }
        fn bounded[T: type + Clone](t: T) -> T { t.clone() }
        fn duplicate(t: Two) -> Two { t.clone() }
        struct Mid { two: Two }
        extend Mid with Clone;
        struct Top { mid: Mid }
        extend Top with Clone;
        struct Node { next: Node?, a: Q[], b: Q[] }
        extend Node with Clone;
        const SHARED = [Q(0)];
        fn global(x: Q[], ro: Q) { var c = (x, SHARED).clone(); c.0[0] = ro; c.1[0].x = 99; }
        fn identity(x: Q[]) -> Q[] { x }
        fn hold(into: Q[][], x: Q[]) { into.append(x); }
        fn make() -> (Q[], Q[]) { const a = [Q(0)]; (a, a) }
    "#;
    for body in [
        "const a = [Q(0)]; var c = (a, a).clone(); c.0[0] = v; var w = c.1[0]; w.x = 99;",
        "const a = [Q(0)]; var c = (a, a).clone(); var l = c.0; var r = c.1; l[0] = v; r[0].x = 99;",
        "const a = [Q(0)]; var c = (a, a).clone(); c.0.append(v); c.1[1].x = 99;",
        "const a = [Q(0)]; var c = [a, a].clone(); c[0][0] = v; c[1][0].x = 99;",
        "const a = [Q(0)]; var c = ([a], a).clone(); c.0[0][0] = v; c.1[0].x = 99;",
        "const a = [Q(0)]; const source = (a, a); var c = [source].clone(); \
         c[0].0[0] = v; c[0].1[0].x = 99;",
        "const a = [Q(0)]; var c = ((a, 1), (a, 2)).clone(); c.0.0[0] = v; c.1.0[0].x = 99;",
        "const a = [Q(0)]; var c = Two(a, a).clone(); c.a[0] = v; c.b[0].x = 99;",
        "const a = [Q(0)]; var c = Two(a, a).clone(); var l = c.a; var r = c.b; \
         l.append(v); r[1].x = 99;",
        "const a = [Q(0)]; var c = [Two(a, a)].clone(); c[0].a[0] = v; c[0].b[0].x = 99;",
        "const a = [Q(0)]; var c = Stack(a, a).clone(); c.items[0] = v; c.spare[0].x = 99;",
        "var rows: Q[][] = []; const a = [Q(0)]; rows.append(a); rows.append(a); \
         var c = (rows[0], rows[1]).clone(); c.0[0] = v; c.1[0].x = 99;",
        "const a = [Q(0)]; pair(a, a, v);",
        "const a = [Q(0)]; fields(Two(a, a), v);",
        "const a = [Q(0)]; var c = bounded(Two(a, a)); c.a[0] = v; c.b[0].x = 99;",
        "const a = [Q(0)]; var c = duplicate(Two(a, a)); c.a[0] = v; c.b[0].x = 99;",
        "const a = [Q(0)]; var c = Mid(Two(a, a)).clone(); c.two.a[0] = v; c.two.b[0].x = 99;",
        "const a = [Q(0)]; var c = Top(Mid(Two(a, a))).clone(); \
         c.mid.two.a[0] = v; c.mid.two.b[0].x = 99;",
        "const a = [Q(0)]; var c = Node(Node(nil, a, a), [], []).clone(); const next = c.next; \
         if next != nil { var l = next.a; l[0] = v; next.b[0].x = 99; }",
        "const same = fn(x: Q[]) -> Q[] { x }; const a = [Q(0)]; \
         var c = ((same)(a), a).clone(); c.0[0] = v; c.1[0].x = 99;",
        "global(SHARED, v);",
        "const a = [Q(0)]; const run = fn[v](x: Q[], y: Q[]) -> nil { \
         var c = (x, y).clone(); c.0[0] = v; c.1[0].x = 99; }; (run)(a, a);",
        "const a = [Q(0)]; const run = fn[a, v](y: Q[]) -> nil { \
         var c = (a, y).clone(); c.0[0] = v; c.1[0].x = 99; }; (run)(a);",
        "const a = [Q(0)]; const rows = [a]; const run = fn[a, rows, v]() -> nil { \
         var c = (rows[0], a).clone(); c.0[0] = v; c.1[0].x = 99; }; (run)();",
        "const a = [Q(0)]; var c = (identity(a), a).clone(); c.0[0] = v; c.1[0].x = 99;",
        "var held: Q[][] = []; const a = [Q(0)]; hold(held, a); \
         var c = (held[0], a).clone(); c.0[0] = v; c.1[0].x = 99;",
        "const a = make(); var c = (a.0, a.1).clone(); c.0[0] = v; c.1[0].x = 99;",
        "const a = [Q(0)]; var c = [(a, [Q(1)]), ([Q(2)], a)].clone(); \
         c[0].0[0] = v; c[1].1[0].x = 99;",
    ] {
        assert_rejects(
            &format!("{INDEPENDENT}{helpers}\nfn main() {{ const v = Q(1); {body} }}"),
            &["cannot mutate through const/read-only access"],
        );
    }
    for body in [
        // A function value may return what it captured.
        "const a = [Q(0)]; const give = fn[a]() -> Q[] { a }; \
         var c = ((give)(), a).clone(); c.0[0] = v; c.1[0].x = 99;",
        "const a = [Q(0)]; const give = fn[a]() -> Q[] { a }; \
         var c = (a, (give)()).clone(); c.0[0] = v; c.1[0].x = 99;",
    ] {
        assert_rejects(
            &format!("{INDEPENDENT}\nfn main() {{ const v = Q(1); {body} }}"),
            &["cannot mutate through const/read-only access"],
        );
    }
    assert_rejects(
        &format!(
            "{INDEPENDENT}
            @async fn later(x: Q[]) -> Q[] {{ x }}
            @async fn main() -> nil {{
                const v = Q(1); const a = [Q(0)];
                var c = (await later(a)!!, a).clone(); c.0[0] = v; c.1[0].x = 99;
            }}"
        ),
        &["cannot mutate through const/read-only access"],
    );
}

#[test]
fn an_unsatisfied_derive_bound_names_the_type_argument_at_fault() {
    let declarations = r#"
        use clone::Clone;
        use eq::Eq;
        struct F { x: int }
        struct B[T: type] { v: T }
        extend[T: type + Clone] B[T] with Clone;
    "#;
    let derive_f = "derive it with `extend F with Clone;`";
    for (body, blamed, by) in [
        (
            "fn main() { const a = [B(F(1))].clone(); }",
            "`F`",
            "`B[F]`",
        ),
        (
            "fn main() { const a = (1, [B(B(F(1)))]).clone(); }",
            "`F`",
            "`B[F]`",
        ),
        (
            "fn main() { const a = [B([F(1)])].clone(); }",
            "`F`",
            "`B[F[]]`",
        ),
        (
            "fn main() { const x: B[F]? = B(F(1)); const a = [x].clone(); }",
            "`F`",
            "`B[F]`",
        ),
        (
            "struct P[A: type, C: type] { a: A, c: C } \
             extend[A: type + Clone, C: type + Clone] P[A, C] with Clone; \
             fn main() { const a = [P(1, F(2))].clone(); }",
            "`F`",
            "`P[int, F]`",
        ),
        (
            "struct C[T: type] { v: T } \
             extend[T: type + Clone] C[T] with Clone { fn clone(self) -> C[T] { self } } \
             fn main() { const a = [C(F(1))].clone(); }",
            "`F`",
            "`C[F]`",
        ),
    ] {
        let error = rejects(&format!("{declarations} {body}"));
        let message = format!("{blamed} does not implement `Clone`");
        assert!(error.contains(&message), "{body}: {error}");
        let note = format!("{by} is `Clone` only when {blamed} is");
        assert!(error.contains(&note), "{body}: {error}");
        assert!(error.contains(derive_f), "{body}: {error}");
        // The derive of the generic struct already exists.
        assert!(!error.contains("T: type + Clone] "), "{body}: {error}");
    }

    // A derived field names the argument too.
    let error = rejects(&format!(
        "{declarations} struct W {{ b: B[F] }} extend W with Clone; fn main() {{}}"
    ));
    assert_rejects_text(
        &error,
        &[
            "field `b` of type `B[F]` does not implement `Clone`",
            "`B[F]` is `Clone` only when `F` is",
            derive_f,
        ],
    );
    // So does a derive checked from the bounds of its template.
    let error = rejects(&format!(
        "{declarations} struct W[T: type] {{ b: B[T] }} extend[T: type] W[T] with Clone; \
         fn main() {{}}"
    ));
    assert_rejects_text(
        &error,
        &[
            "`B[T]` is `Clone` only when `T` is",
            "add a `+ Clone` bound to the type parameter",
        ],
    );
}

#[test]
fn clone_help_does_not_suggest_a_derive_that_already_exists() {
    let declarations = r#"
        use clone::Clone;
        use eq::Eq;
        struct F { x: int }
    "#;
    // Another bound of the implementation fails.
    let error = rejects(&format!(
        "{declarations} struct D[T: type] {{ v: T }} \
         extend[T: type + Clone + Eq[T]] D[T] with Clone; extend F with Clone; \
         fn main() {{ const a = [D(F(1))].clone(); }}"
    ));
    assert_rejects_text(
        &error,
        &[
            "`D[F]` does not implement `Clone`",
            "its `Clone` implementation requires `F` to implement `eq::Eq[F]`",
            "implement `eq::Eq[F]` for `F`",
        ],
    );
    assert!(!error.contains("derive it with"), "{error}");
    // The implementation covers other type arguments only.
    let error = rejects(&format!(
        "{declarations} struct S[T: type] {{ v: T }} extend S[int] with Clone; \
         fn main() {{ const a = [S(F(1))].clone(); }}"
    ));
    assert_rejects_text(
        &error,
        &[
            "`S[F]` does not implement `Clone`",
            "`clone::Clone` is implemented for `S[int]`, which does not cover `S[F]`",
        ],
    );
    assert!(!error.contains("derive it with"), "{error}");
}

#[track_caller]
fn assert_rejects_text(error: &str, expected: &[&str]) {
    for part in expected {
        assert!(error.contains(part), "missing {part:?} in:\n{error}");
    }
}
