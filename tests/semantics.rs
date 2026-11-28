use cog::{bytecode, interpreter, project};

fn compile(source: &str) -> cog::backend::CompiledProgram {
    let error_import = if source.contains("use err::*;") {
        ""
    } else {
        "use err::Error;"
    };
    let source = format!("@!include(\"std\") use io; {error_import}\n{source}");
    let compiled =
        project::compile_source("semantics.cog", &source).unwrap_or_else(|e| panic!("{e}"));
    bytecode::decode(&bytecode::encode(&compiled).unwrap()).unwrap()
}

#[test]
fn numeric_literal_forms_run_through_the_vm() {
    assert_eq!(
        run(r#"
        fn main() {
            io::println(1_000);
            io::println(0x2A);
            io::println(1.25e2);
            io::println(7E-2);
        }
    "#),
        "1000\n42\n125\n0.07\n"
    );
}

#[test]
fn nested_numeric_tuple_fields_read_write_and_interpolate_after_round_trip() {
    assert_eq!(
        run(r#"
        fn main() {
            var nested = (((10, 20), 30), (40, 50));
            const alias = nested;
            io::println(nested.0.0.1);
            nested.0.0.0 = 11;
            nested.1.1 += 2;
            io::println(alias.0.0.0);
            io::println($"{nested.0.0.0}:{nested.1.1}");
            io::println($"nested={$"{nested.0.0.0}:{nested.1.1}"}");
            io::println((nested.0).0.1);
            io::println(1.25e2);
            io::println(7E-2);
        }
        "#),
        "20\n11\n11:52\nnested=11:52\n20\n125\n0.07\n"
    );
}

#[test]
fn declared_tuple_contract_survives_initial_error_and_aliases_after_round_trip() {
    assert_eq!(
        run(r#"
        fn main() {
            var pair: (int, str) = (1 / 0, "kept");
            const alias = pair;
            overwrite(pair, "wrong");
            overwrite(pair, 42);
            io::println(alias.0);
            io::println(alias.1);
        }
        fn overwrite(pair, replacement) {
            try { pair.0 = replacement; }
            catch(error) { io::println(error.error_kind()); }
        }
        "#),
        "TypeMismatch\n42\nkept\n"
    );
}

#[test]
fn nominal_struct_field_contract_survives_dynamic_alias_and_nullable_writes() {
    assert_eq!(
        run(r#"
        struct Box { value: int, note: str? }
        struct TypedBox[T: type] { value: T }
        fn overwrite(item, replacement) {
            try { item.value = replacement; }
            catch(error) { io::println(error.error_kind()); }
        }
        fn main() {
            var item = Box(7, nil);
            const alias = item;
            overwrite(item, "wrong");
            io::println(alias.value);
            overwrite(item, 9);
            item.note = "ready";
            io::println(item.value);
            io::println(item.note);
            var generic = TypedBox(11);
            overwrite(generic, "wrong");
            io::println(generic.value);
        }
        "#),
        "TypeMismatch\n7\n9\nready\nTypeMismatch\n11\n"
    );
}

#[test]
fn numeric_tuple_fields_parse_without_source_and_reject_exponent_indices() {
    let tokens =
        cog::lexer::tokenize("fn main() { const pair = ((10, 20), 30); pair.0.1 }").unwrap();
    cog::hlparser::parse_program(&tokens).unwrap();

    for field in ["0e1", "0.1e2", "0.1E-2"] {
        for expression in [format!("pair.{field}"), format!("$\"{{pair.{field}}}\"")] {
            let source = format!("fn main() {{ const pair = ((10, 20), 30); {expression} }}");
            let parsed = cog::frontend::parse("fields.cog", source);
            assert!(
                parsed.diagnostics.iter().any(|diagnostic| {
                    diagnostic.code == "E0002" && diagnostic.message.contains("expected identifier")
                }),
                "{expression}: {}",
                cog::frontend::render(&parsed.diagnostics)
            );
        }
    }
}

#[test]
fn main_accepts_only_no_parameters_or_one_str_array_argument() {
    let accepted =
        cog::project::compile_source("main.cog", "@!include(\"std\") fn main(args: str[]) {}");
    assert!(accepted.is_ok(), "{accepted:?}");

    for source in [
        "@!include(\"std\") fn main(args: int[]) {}",
        "@!include(\"std\") fn main(input: str[]) {}",
        "@!include(\"std\") fn main(args: str, rest: str[]) {}",
        "@!include(\"std\") fn main(args: str[] = [\"default\"]) {}",
        "@!include(\"std\") fn main(args: str[]?) {}",
    ] {
        let error = cog::project::compile_source("main.cog", source).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`main` must take no parameters or exactly `args: str[]`"),
            "unexpected diagnostic for {source}: {error}"
        );
    }
}

#[test]
fn continue_skips_to_the_next_while_and_for_iteration() {
    assert_eq!(
        run(r#"
        fn main() {
            var count = 0;
            var total = 0;
            while count < 6 {
                count += 1;
                if count % 2 == 0 { continue; }
                total += count;
            }
            for index in 0..5 {
                if index == 2 { continue; }
                total += index;
            }
            io::println(total);
        }
    "#),
        "17\n"
    );
}

#[test]
fn continue_runs_iteration_defers_but_keeps_outer_defers() {
    assert_eq!(
        run(r#"
        fn main() {
            defer { io::print("outer"); }
            var count = 0;
            while count < 2 {
                defer { io::println(count); }
                count += 1;
                continue;
                io::println("unreachable");
            }
            io::println("done");
        }
    "#),
        "1\n2\ndone\nouter"
    );
}

#[test]
fn continue_outside_a_loop_is_diagnosed() {
    let error = cog::project::compile_source("continue.cog", "fn main() { continue; }")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("`continue` used outside of a loop"),
        "{error}"
    );
}

#[test]
fn await_stays_valid_when_function_body_is_rechecked_after_dynamic_refinement() {
    let source = r#"
@async fn load() { [1, 2] }
@async fn handle(items) { items }
@async fn main() -> nil {
    var notes = await load()!!;
    var n = 0;
    while n < 2 {
        notes = await handle(notes)!!;
        n = n + 1;
    }
}
"#;
    cog::project::compile_source("await_recheck.cog", source)
        .unwrap_or_else(|error| panic!("{error}"));
}

fn run(source: &str) -> String {
    let mut output = Vec::new();
    interpreter::run_with(&compile(source), &mut output).unwrap();
    String::from_utf8(output).unwrap()
}

#[test]
fn division_and_remainder_reject_both_signs_of_floating_zero() {
    use cog::error::RuntimeError;

    for operation in ["/", "%"] {
        for numerator in ["1", "1.0", "\"NaN\" as float", "\"inf\" as float"] {
            for denominator in ["0", "0.0", "-0.0"] {
                let program = compile(&format!(
                    "fn main() {{ (({numerator}) {operation} ({denominator}))!!; }}"
                ));
                let result = interpreter::run_with(&program, &mut Vec::new());
                assert!(
                    matches!(result, Err(RuntimeError::DivisionByZero)),
                    "{numerator:?} {operation:?} {denominator:?}: {result:?}"
                );
            }
        }
    }
}

#[test]
fn nan_denominators_preserve_float_arithmetic_results() {
    assert_eq!(
        run(r#"
        fn main() {
            const nan = "NaN" as float;
            io::println(1 / nan);
            io::println(1.0 / nan);
            io::println(1 % nan);
            io::println(1.0 % nan);
        }
    "#),
        "NaN\nNaN\nNaN\nNaN\n"
    );
}

#[test]
fn error_patterns_inspect_scrutinees_once_without_entering_catch() {
    assert_eq!(
        run(r#"
        var calls = 0;
        fn failed() { calls += 1; return 1 / 0; }
        fn main() {
            const explicit = Error::IndexOutOfBounds(3, 2);
            try {
                when failed() is Error { io::println(calls == 1); }
                else { crash("expected Error"); }
                when failed() is Error::DivisionByZero if calls == 2 { io::println("specific"); }
                else { crash("scrutinee evaluated twice"); }
                io::println(when ("bad" as int) is Error::ParseFailure { true } else { false });
                io::println(when 7 is Error { true } else { false });
                io::println(when nil is Error { true } else { false });
                io::println(when explicit is Error::IndexOutOfBounds { true } else { false });
                io::println(when explicit is Error::Overflow { true } else { false });
                const fake = { __tag__: "Error::IndexOutOfBounds" };
                io::println(when fake is Error::IndexOutOfBounds { true } else { false });
            } catch(e) { crash(e); }
        }
    "#),
        "true\nspecific\ntrue\nfalse\nfalse\ntrue\nfalse\nfalse\n"
    );
}

#[test]
fn when_preserves_payload_bindings_guards_and_type_patterns() {
    assert_eq!(
        run(r#"
        fn main() {
            const value = Error::IndexOutOfBounds(3, 2);
            when value is Error::IndexOutOfBounds(index, length) if index > length {
                io::println(index); io::println(length);
            } else { crash("payload pattern failed"); }
            when value is Error::IndexOutOfBounds { io::println("variant"); }
            when value is Error { io::println("error"); }
            when value is Error::ParseFailure { crash("wrong variant"); }
            else { io::println("fallback"); }
            io::println(match value { Error => 9 });
            when (when value is Error { true } else { false }) is bool { io::println("nested pattern"); }
        }
    "#),
        "3\n2\nvariant\nerror\nfallback\n9\nnested pattern\n"
    );
}

#[test]
fn nominal_enum_patterns_do_not_confuse_similarly_named_variants() {
    assert_eq!(
        run(r#"
        enum Left { Data(value: int), Empty }
        enum Right { Data(value: int), Empty }
        fn main() {
            const value = Left::Data(7);
            io::println(when value is Left { true } else { false });
            io::println(when value is Right { true } else { false });
            io::println(when value is Left::Data { true } else { false });
            io::println(when value is Right::Data { true } else { false });
            when value is Left::Data(payload) if payload == 7 { io::println(payload); }
            when value is Right::Data { crash("different enum matched"); }
            else { io::println("different"); }
            io::println(match value { Left => 8 });
        }
    "#),
        "true\nfalse\ntrue\nfalse\n7\ndifferent\n8\n"
    );
}

#[test]
fn struct_type_tests_match_only_records_built_by_the_named_struct() {
    assert_eq!(
        run(r#"
        struct Point { x: int }
        struct Other { x: int }
        struct UserId(int);
        struct Marker;
        enum Shape { Point(x: int) }
        var evaluations = 0;
        fn point() -> Point { evaluations += 1; Point(x: 1) }
        fn is_point[T: type](value: T) -> bool { when value is Point { true } else { false } }
        fn main() {
            const missing: Point? = nil;
            io::println(when point() is Point { true } else { false });
            io::println(evaluations);
            io::println(when Other(x: 1) is Point { true } else { false });
            io::println(when missing is Point { true } else { false });
            io::println(when (1 / 0) is Point { true } else { false });
            io::println(when { x: 1 } is Point { true } else { false });
            io::println(when Shape::Point(1) is Point { true } else { false });
            io::println(when Point(x: 1) is Shape { true } else { false });
            io::println(when UserId(4) is UserId { true } else { false });
            io::println(when Marker() is Marker { true } else { false });
            io::println(when Marker() is UserId { true } else { false });
            io::println($"{is_point(Point(x: 2))} {is_point(2)} {is_point(Other(x: 2))}");
            const label = match missing {
                Point => "point",
                nil => "nil",
                _ => "other",
            };
            io::println(label);
            const leaf = Point(x: 1 / 0);
            when leaf is Point { io::println("leaf error keeps the struct"); }
            when leaf.x is Point { crash("an Error matched a struct type test"); }
        }
    "#),
        "true\n1\nfalse\nfalse\nfalse\nfalse\nfalse\nfalse\ntrue\ntrue\nfalse\n\
         true false false\nnil\nleaf error keeps the struct\n"
    );
}

#[test]
fn comptime_struct_type_tests_match_runtime_identity() {
    assert_eq!(
        run(r#"
        struct Point { x: int }
        struct Other { x: int }
        @comptime fn is_point(value: Point) -> bool { when value is Point { true } else { false } }
        @comptime fn other_is_point(value: Other) -> bool {
            when value is Point { true } else { false }
        }
        @comptime const YES: bool = is_point(Point(x: 1));
        @comptime const NO: bool = other_is_point(Other(x: 1));
        fn main() { io::println($"{YES} {NO}"); }
    "#),
        "true false\n"
    );
}

#[test]
fn comptime_aggregates_keep_types_through_reads_and_materialization() {
    assert_eq!(
        run(r#"
        use clone;
        struct Box[T: type] { value: T }
        struct Buffer[T: type] { values: T[] }
        enum Mode { Fast, Limit(values: int?[], count: int) }
        @comptime const EMPTY: int[] = [];
        @comptime const VALUES: int?[] = [2, 3, 5, 7];
        @comptime const INDEX = len(VALUES) - 2;
        @comptime const DEFAULT: Mode = Mode::Limit(count: 1, values: VALUES);
        @comptime const FAST = Mode::Fast();
        @comptime const MODES: Mode[] = [FAST, DEFAULT];
        @comptime fn count(mode: Mode) -> int {
            match mode {
                Mode::Limit(values, n) if values.len() > n => values.len() + n,
                _ => 0,
            }
        }
        @comptime const TOTAL = count(MODES[1]);
        @comptime const PICK = match FAST { Mode::Fast => VALUES[INDEX], _ => nil };
        @comptime fn pack() -> (int[], int?[]) { ([], VALUES) }
        @comptime const EMPTY_BOX: Box[int[]] = Box([]);
        @comptime const BUFFER = Buffer([PICK, DEFAULT.count]);
        @comptime const FIRST = BUFFER.values[0];
        @comptime const BOX = Box(pack());
        @comptime const PAIR = BOX.value;
        @comptime const FROM_PAIR = PAIR.1;
        @comptime const SAFE = VALUES[20] ?! 0;
        @comptime const COORDS: (int, int) = (1, 2);
        @comptime const OPTIONAL_COORDS: (int?, int) = COORDS;
        fn main() {
            @comptime const LOCAL = (EMPTY_BOX.value, FROM_PAIR);
            io::println(FIRST);
            io::println(SAFE);
            var coords = OPTIONAL_COORDS.clone();
            coords.0 = nil;
            io::println(coords.0);
            var empty = LOCAL.0.clone();
            var copy = LOCAL.1.clone();
            empty.append(9);
            copy.append(nil);
            io::println($"{empty}:{copy}:{VALUES}:{TOTAL}:{PICK}");
            io::println(match DEFAULT { Mode::Limit(values, n) => values[n], _ => nil });
        }
        "#),
        "5\n0\nnil\n[9]:[2, 3, 5, 7, nil]:[2, 3, 5, 7]:5:5\n3\n"
    );
}

#[test]
fn comptime_struct_comparison_is_a_diagnostic() {
    let prelude = "use eq::Eq;
        struct P { x: int }
        extend P with Eq[P] { fn eq(self, other: P) -> bool { true } }
        struct Plain { x: int }
        struct Box[T: type] { value: T }
        enum E { Data(p: P), Empty }";
    for declaration in [
        "@comptime const X = P(1) == P(2);",
        "@comptime const X = P(1) != P(2);",
        "@comptime const X = Plain(1) == Plain(1);",
        "@comptime const X = Box(1) == Box(1);",
        "@comptime const X = [P(1)] == [P(1)];",
        "@comptime const X = (1, Plain(1)) != (1, Plain(1));",
        "@comptime const X = E::Data(P(1)) == E::Empty();",
        "@comptime const X = [[(0, E::Data(P(1)))]] == [];",
        "@comptime fn same(a: P, b: P) -> bool { a == b } @comptime const X = same(P(1), P(1));",
    ] {
        let source = format!("@!include(\"std\") {prelude} {declaration} fn main() {{}}");
        let error = project::compile_source("comptime_eq.cog", &source).unwrap_err();
        assert!(
            error.contains("error[E4001]")
                && error.contains("struct comparison is not supported at comptime"),
            "{declaration}: {error}"
        );
    }
    assert_eq!(
        run(r#"
        struct P { x: int }
        @comptime const ABSENT = P(1) == nil;
        @comptime const PRESENT = nil != P(1);
        @comptime const FIELDS = P(1).x == P(1).x;
        fn main() { io::println((ABSENT, PRESENT, FIELDS)); }
        "#),
        "[false, true, true]\n"
    );
}

#[test]
fn comptime_aggregate_errors_are_diagnostics() {
    for (body, message) in [
        ("@comptime const X = [1][-1]; fn main() {}", "out of bounds"),
        (
            "@comptime const X = (1, 2).2; fn main() {}",
            "out of bounds",
        ),
        (
            "@comptime const X: int[] = [\"wrong\"]; fn main() {}",
            "type mismatch",
        ),
        (
            "@comptime const X = [1]; fn main() { X.append(2); }",
            "cannot mutate through const",
        ),
        ("@comptime const X = [1 / 0]; fn main() {}", "division"),
        (
            "@comptime const X = len([1, \"wrong\"]); fn main() {}",
            "type mismatch",
        ),
        (
            "@comptime const X = ([1], 2); fn main() { X.0[0] = 3; }",
            "cannot mutate through const",
        ),
        (
            "enum E { Data(items: int[]) } @comptime const X = E::Data([1]); fn main() { X.items.append(2); }",
            "cannot mutate through const",
        ),
        (
            "enum E { A, B } @comptime const X = match E::A() { E::A => 1 }; fn main() {}",
            "non-exhaustive",
        ),
        (
            "enum E { A, B } fn runtime() -> int { 2 } @comptime const X = match E::A() { E::A => 1, _ => runtime() }; fn main() {}",
            "runtime-only",
        ),
        (
            "enum E { A, B } @comptime const X = match E::A() { E::A => 1, _ => { var x = 0; x = 2; x } }; fn main() {}",
            "not supported",
        ),
        (
            "trait Length { fn len(self) -> int; } @comptime extend int[] with Length { fn len(self) -> int { 9 } } @comptime const X = [1].len(); fn main() {}",
            "extension method len() cannot execute at comptime",
        ),
        (
            "@comptime fn deep() -> int[] { deep() } @comptime const X = deep(); fn main() {}",
            "depth limit",
        ),
    ] {
        let error = project::compile_source("bad.cog", body).unwrap_err();
        assert!(error.to_lowercase().contains(message), "{body}: {error}");
    }
}

#[test]
fn comptime_large_table_round_trips_within_the_evaluator_budget() {
    let table = |count: usize| "7,".repeat(count);
    let source = format!(
        "@comptime const TABLE = [{}];
         @comptime const LAST = TABLE[len(TABLE) - 1];
         fn main() {{ io::println(TABLE.len()); io::println(LAST); }}",
        table(8192)
    );
    assert_eq!(run(&source), "8192\n7\n");

    let oversized = format!(
        "@comptime const TABLE: int[] = [{}]; fn main() {{}}",
        table(50_001)
    );
    let error = project::compile_source("large.cog", &oversized).unwrap_err();
    assert!(error.contains("comptime evaluator step limit exceeded"));
}

#[test]
fn comptime_aggregate_type_depth_limit_is_a_diagnostic() {
    use std::fmt::Write as _;

    let mut source = String::from("@comptime const N0 = [1];");
    for depth in 1..70 {
        write!(source, "@comptime const N{depth} = [N{}];", depth - 1).unwrap();
    }
    source.push_str("fn main() {}");
    let error = project::compile_source("deep.cog", &source).unwrap_err();
    assert!(
        error.contains("depth limit") || error.contains("type nesting is too deep"),
        "{error}"
    );
}

const COMPTIME_AGGREGATE_PARITY: &str = r#"
    enum Mode { Fast, Limit(pair: (int[], int)) }
    @comptime const TABLE: int[] = [2, 3, 5, 7];
    @comptime const SETTING = Mode::Limit((TABLE, TABLE[2]));
    @comptime const FAST = Mode::Fast();
    @comptime const OFFSET = match FAST { Mode::Fast => 1, Mode::Limit(_) => 0 };

    @inline("never")
    fn score(i: int) -> int { TABLE[i % 4] + OFFSET }

    fn main() {
        var sum = 0;
        for i in 0..6000 { sum += score(i); }
        io::println(sum);
        io::println(match SETTING { Mode::Limit(pair) => pair.0[3] + pair.1, _ => 0 });
    }
"#;

#[test]
fn comptime_aggregates_agree_in_vm_and_jit() {
    let artifact = compile(COMPTIME_AGGREGATE_PARITY);
    for jit in [false, true] {
        let mut output = Vec::new();
        let mut context = cog::runtime::RuntimeContext::new(&mut output, Default::default());
        context.configure_jit(jit, None, false);
        interpreter::run_with_context(&artifact, &mut context).unwrap();
        drop(context);
        assert_eq!(output, b"31500\n12\n");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "requires a C compiler and the Cog AOT runtime archive"]
fn comptime_aggregates_agree_in_aot() {
    let artifact = compile(COMPTIME_AGGREGATE_PARITY);
    let executable = std::env::temp_dir().join(format!("cog-comptime-aot-{}", std::process::id()));
    cog::native::build_executable(&artifact, &executable).unwrap();
    let output = std::process::Command::new(&executable).output().unwrap();
    std::fs::remove_file(executable).unwrap();
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(output.stdout, b"31500\n12\n");
}

#[test]
fn a_struct_pattern_covers_a_non_nil_scrutinee_of_that_struct() {
    assert_eq!(
        run(r#"
        struct Point { x: int }
        struct Holder { point: Point? }
        fn origin() -> Point { Point(x: 4) }
        fn parameter(point: Point) -> int { match point { Point => point.x } }
        fn optional(point: Point?) -> str {
            match point { Point => "point", nil => "nil" }
        }
        fn reordered(holder: Holder) -> str {
            match holder.point { nil => "nil", Point => "point" }
        }
        fn main() {
            io::println(parameter(Point(x: 1)));
            const local = Point(x: 2);
            const copy = local;
            io::println(match local { Point => local.x });
            io::println(match copy { Point => 3 });
            io::println(match origin() { Point => 4 });
            io::println(match Point(x: 5) { Point => 5 });
            const closure = fn(point: Point) -> int { match point { Point => point.x } };
            io::println((closure)(Point(x: 6)));
            io::println($"{optional(Point(x: 1))} {optional(nil)}");
            io::println(reordered(Holder(point: nil)));
            io::println(reordered(Holder(point: Point(x: 1))));
        }
    "#),
        "1\n2\n3\n4\n5\n6\npoint nil\nnil\npoint\n"
    );
}

#[test]
fn a_struct_pattern_alone_does_not_cover_possible_nil_or_other_types() {
    let nilable = "the scrutinee may be nil";
    let missing = "add missing variants or a `_` arm";
    for (body, expected) in [
        (
            "fn f(point: Point?) { match point { Point => 1 }; }",
            nilable,
        ),
        (
            "fn find() -> Point? { nil } fn f() { match find() { Point => 1 }; }",
            nilable,
        ),
        (
            "fn f(holder: Holder) { match holder.point { Point => 1 }; }",
            nilable,
        ),
        (
            "fn f(source: Point?) { const point: Point? = source; match point { Point => 1 }; }",
            nilable,
        ),
        (
            "fn f(point: Point) { match point { Point if point.x > 0 => 1 }; }",
            missing,
        ),
        (
            "fn f(point: Point?) { match point { Point => 1, nil if true => 2 }; }",
            nilable,
        ),
        ("fn f(value) { match value { Point => 1 }; }", missing),
        (
            "fn f(value) { match value { Point => 1, nil => 2 }; }",
            missing,
        ),
        (
            "fn f(point: Point) { match point { Other => 1 }; }",
            missing,
        ),
        ("fn f(value: int) { match value { Point => 1 }; }", missing),
        ("fn f(point: Point) { match point { nil => 1 }; }", missing),
    ] {
        let source = format!(
            "@!include(\"std\") struct Point {{ x: int }} struct Other {{ x: int }} \
             struct Holder {{ point: Point? }} {body} fn main() {{}}"
        );
        let error = project::compile_source("main.cog", &source).expect_err(body);
        assert!(error.contains("E2003"), "{body}: {error}");
        assert!(error.contains(expected), "{body}: {error}");
    }
}

#[test]
fn struct_type_tests_reject_generic_struct_templates() {
    let source = r#"
        @!include("std")
        struct Box[T: type] { value: T }
        fn main() { const box = Box(1); when box is Box { crash("unreachable"); } }
    "#;
    let error = project::compile_source("main.cog", source).unwrap_err();
    assert!(
        error.contains("type test on generic struct `Box` is not supported"),
        "{error}"
    );
}

#[test]
fn user_clone_copies_recursive_optional_struct_fields() {
    assert_eq!(
        run(r#"
        use clone;
        use clone::Clone;
        struct Node { value: int, next: Node? }
        extend Node with Clone {
            fn clone(self) -> Node {
                const next = self.next;
                Node(value: self.value, next: if next != nil { next.clone() })
            }
        }
        fn link(node: Node) -> Node { node.next ?? Node(value: 0, next: nil) }
        fn main() {
            var head = Node(value: 1, next: Node(value: 2, next: Node(value: 3, next: nil)));
            const copy = head.clone();
            const generic = clone::value(head);
            head.value = 10;
            var second = link(head);
            second.value = 20;
            const copied = link(copy);
            const last = link(copied);
            io::println($"{head.value} {link(head).value} {copy.value} {copied.value}");
            io::println($"{last.value} {link(generic).value}");
            io::println(when last.next is Node { "linked" } else { "end" });
        }
    "#),
        "10 20 1 2\n3 2\nend\n"
    );
}

#[test]
fn primitive_patterns_inspect_values_without_casting_nullable_bindings() {
    assert_eq!(
        run(r#"
        fn main() {
            const n: int? = 1;
            io::println(when n is int { true } else { false });
            io::println(when n is float { true } else { false });
            io::println(when nil is nil { true } else { false });
            io::println(when "42" is str { true } else { false });
            io::println(when "42" is int { true } else { false });
            when 1 + 2 is int { io::println(when false is bool { true } else { false }); }
            when nil is nil { io::println("nil"); }
            const good: bool = when n is int { true } else { false }; io::println(good);
        }
    "#),
        "true\nfalse\ntrue\ntrue\nfalse\ntrue\nnil\ntrue\n"
    );
    assert_eq!(
        run(
            "fn main() { const n: int? = 1; when n is int { const refined: int = n; io::println(refined); } }"
        ),
        "1\n"
    );
}

#[test]
fn logical_operators_skip_unneeded_side_effects_and_errors() {
    assert_eq!(
        run(r#"
        fn side() -> bool { io::println("side"); return true; }
        fn main() {
            io::println(false && side());
            io::println(true || side());
            io::println(false && ((1 / 0) > 0));
            io::println(true || ((1 / 0) > 0));
            io::println(true && side());
            io::println(false || side());
        }
    "#),
        "false\ntrue\nfalse\ntrue\nside\ntrue\nside\ntrue\n"
    );
}

#[test]
fn dynamic_invalid_logical_operand_is_an_error_value_without_evaluating_rhs() {
    assert_eq!(
        run(r#"
        fn value() { return "text"; }
        fn side() { io::println("side"); return true; }
        fn main() { const x = value() && side(); when x is Error { io::println(true); } }
    "#),
        "true\n"
    );
}

#[test]
fn compound_assignment_evaluates_receiver_and_index_once_in_order() {
    assert_eq!(
        run(r#"
        var values = [10];
        fn receiver() { io::println("receiver"); return values; }
        fn index() { io::println("index"); return 0; }
        fn rhs() { io::println("rhs"); return 3; }
        fn main() { receiver()[index()] += rhs(); io::println(values[0]); }
    "#),
        "receiver\nindex\nrhs\n13\n"
    );
}

#[test]
fn compound_assignment_preserves_generic_method_resolution_in_rhs() {
    assert_eq!(
        run(r#"
        use collections;
        fn main() {
            var values = collections::Map::new[int, int]();
            for index in 0..3 { values.set(index, index * 2)!!; }
            var checksum = 0;
            for index in 0..3 { checksum += values.get(index)!!; }
            io::println(checksum);
        }
    "#),
        "6\n"
    );
}

#[test]
fn logical_compound_assignment_skips_rhs_and_evaluates_index_once() {
    assert_eq!(
        run(r#"
        fn index() { io::println("index"); return 0; }
        fn side() { io::println("side"); return true; }
        fn main() {
            var a = [false]; a[index()] &&= (side() as bool); io::println(a[0]);
            var b = [true]; b[index()] ||= (side() as bool); io::println(b[0]);
        }
    "#),
        "index\nfalse\nindex\ntrue\n"
    );
}

#[test]
fn patterns_bind_payload_by_position_and_guard_failure_falls_through() {
    assert_eq!(
        run(r#"
        enum Message { Data(code: int), Empty }
        fn main() {
            const msg = Message::Data(7);
            when msg is Message::Data(first) if first > 10 | Message::Data(other) if other == 7 {
                io::println("selected");
            } else { io::println("wrong"); }
            when msg is Message::Empty { io::println("wrong"); }
            else { io::println("fallback"); }
            const n = when msg is Message::Data(value) if false { 1 }
                else { 2 };
            io::println(n);
            io::println(match msg { Message::Data(renamed) => renamed, Message::Empty => 0 });
        }
    "#),
        "selected\nfallback\n2\n7\n"
    );
}

#[test]
fn equal_variant_names_from_different_enums_do_not_match() {
    assert_eq!(
        run(r#"
        enum A { Value(code: int) }
        enum B { Value(code: int) }
        fn opaque(value) { return value; }
        fn main() {
            const a = opaque(A::Value(7));
            io::println(match a { B::Value(n) => 100, A::Value(n) => n, _ => 0 });
        }
    "#),
        "7\n"
    );
}

#[test]
fn invalid_payload_patterns_and_nonexhaustive_matches_are_diagnosed() {
    for (source, message) in [
        (
            "enum E { V(code: int) } fn main() { E::V(\"bad\"); }",
            "type mismatch",
        ),
        (
            "enum E { V(code: int) } fn main() { const e = E::V(1); match e { E::V() => 1, _ => 0 } }",
            "expects 1 binding",
        ),
        (
            "enum E { V(code: int), Empty } fn main() { const e = E::V(1); match e { E::V(n) => n } }",
            "non-exhaustive",
        ),
        (
            "enum E { V } fn main() { const e = E::V(); match e { E::Missing => 1, _ => 0 } }",
            "Missing",
        ),
        (
            "enum E { V(code: int) } fn main() { const e = E::V(1); match e { E::V(n) => { const s: str = n; }, _ => 0 } }",
            "type mismatch",
        ),
    ] {
        let errors = project::compile_source("bad.cog", source).unwrap_err();
        assert!(errors.contains(message), "{errors}");
    }
}

#[test]
fn try_stops_on_initializer_error_before_following_side_effects() {
    assert_eq!(
        run(r#"
        fn main() {
            try { const bad = 1 / 0; io::println("wrong"); 7; }
            catch(e) { io::println(e.error_kind()); }
            io::println("continued");
        }
    "#),
        "DivisionByZero\ncontinued\n"
    );
}

#[test]
fn try_cleans_partial_operands_and_runs_defer_once_before_catch() {
    assert_eq!(
        run(r#"
        fn pair(a, b) { return a + b; }
        fn main() {
            const n = 100 + (try {
                defer { io::println("cleanup"); }
                pair(20, 3 + (1 / 0))
            } catch(e) { io::println("caught"); 7 });
            io::println(n);
            io::println(3 + 4);
        }
    "#),
        "cleanup\ncaught\n107\n7\n"
    );
}

#[test]
fn nested_catch_errors_go_to_outer_handler_and_manual_inspection_is_allowed() {
    assert_eq!(
        run(r#"
        fn main() {
            try {
                when 1 / 0 is Error { io::println(true); }
                try { const failed = 1 / 0; } catch(inner) { const failed = "bad" as int; }
                io::println("wrong");
            } catch(outer) { io::println(outer.error_kind()); }
            const bad = 1 / 0;
            io::println("outside"); when bad is Error { io::println(true); }
        }
    "#),
        "true\nParseFailure\noutside\ntrue\n"
    );
}

#[test]
fn errors_are_enum_patterns_inside_and_outside_catch() {
    assert_eq!(
        run(r#"

        fn main() {
            const bad = [1][4];
            io::println(match bad {
                Error::IndexOutOfBounds(position, length) => position + length,
                _ => 0
            });
            const parsed = "text" as int;
            when parsed is Error::ParseFailure(source, target) {
                io::println(source); io::println(target);
            } else { io::println("wrong"); }
            try { const failed = 1 / 0; }
            catch(e) {
                io::println(match e { Error::DivisionByZero => "zero", _ => "other" });
            }
            try { const e = Error::MissingField("name"); io::println("wrong"); }
            catch(e) {
                io::println(match e { Error::MissingField(field) => field, _ => "other" });
            }
            const e = Error::Overflow();
            when e is Error { io::println(true); } io::println(e.error_kind());
        }
    "#),
        "5\nstr\nint\nzero\nname\ntrue\nOverflow\n"
    );
}

#[test]
fn error_native_namespace_and_wildcard_imports_still_resolve() {
    assert_eq!(
        run(r#"
        use err::*;
        fn main() {
            const bad = 1 / 0;
            io::println(kind(bad));
            io::println(match bad { Error::DivisionByZero => 1, _ => 0 });
        }
    "#),
        "DivisionByZero\n1\n"
    );
}

#[test]
fn error_inspection_inside_try_is_explicit_handling() {
    assert_eq!(
        run(r#"
        use err;

        fn main() {
            try {
                when 1 / 0 is Error { io::println(true); }
                io::println(err::kind("bad" as int));
                io::println(match 1 / 0 { Error::DivisionByZero => 10, _ => 0 });
                io::println("done");
            } catch(e) { io::println("wrong"); }
        }
    "#),
        "true\nParseFailure\n10\ndone\n"
    );
}

#[test]
fn failed_index_assignment_is_caught_before_following_statements() {
    assert_eq!(
        run(r#"
        fn main() {
            var a = [1];
            try { a[5] = 10; io::println("wrong"); }
            catch(e) { io::println(e.error_kind()); }
            io::println(a[0]);
        }
    "#),
        "IndexOutOfBounds\n1\n"
    );
}

#[test]
fn catch_binding_does_not_shadow_try_body() {
    assert_eq!(
        run(r#"
        fn main() {
            const e = 12;
            try { io::println(e); } catch(e) { io::println("wrong"); }
            io::println(e);
        }
    "#),
        "12\n12\n"
    );
}

#[test]
fn cleanup_errors_run_remaining_defers_before_catch_once() {
    assert_eq!(
        run(r#"
        fn main() {
            defer { io::println("outer"); }
            try {
                defer { io::println("first"); }
                defer { io::println("failing"); const e = 1 / 0; io::println("wrong"); }
                io::println("body");
            } catch(e) { io::println(e.error_kind()); }
            io::println("after");
        }
    "#),
        "body\nfailing\nfirst\nDivisionByZero\nafter\nouter\n"
    );
}

#[test]
fn early_return_cleanup_uses_handler_from_its_own_scope() {
    assert_eq!(
        run(r#"
        fn work() {
            defer { io::println("outer cleanup"); }
            try {
                defer { io::println("inner cleanup"); }
                return 7;
            } catch(e) { io::println("wrong"); }
        }
        fn main() { io::println(work()); }
    "#),
        "inner cleanup\nouter cleanup\n7\n"
    );
}

#[test]
fn cleanup_cannot_transfer_control_outside_its_own_block() {
    for source in [
        "fn main() { defer { return 1; } }",
        "fn main() { while true { defer { break; } break; } }",
        "fn main() { while true { defer { continue; } break; } }",
    ] {
        assert!(project::compile_source("cleanup.cog", source).is_err());
    }
}

#[test]
fn failed_conditions_produce_errors_without_executing_either_branch() {
    assert_eq!(
        run(r#"
        fn bad() { return "bad"; }
        fn work() {
            defer { io::println("cleanup"); }
            if bad() { io::println("wrong"); } else { io::println("wrong"); }
            io::println("wrong");
        }
        fn main() {
            const value = if bad() { 1 } else { 2 };
            io::println(value.error_kind());
            const called = work(); io::println(called.error_kind());
            try { while bad() { io::println("wrong"); } }
            catch(e) { io::println(e.error_kind()); }
            io::println("after");
        }
    "#),
        "TypeMismatch\ncleanup\nTypeMismatch\nTypeMismatch\nafter\n"
    );
}

#[test]
fn condition_and_index_observation_propagates_before_later_side_effects() {
    assert_eq!(
        run(r#"
        var effects = 0;
        fn failed_bool() -> bool { return Error::Unordered(); }
        fn failed_index() -> int { return Error::Unordered(); }
        fn touch() -> bool { effects += 1; true }
        fn touch_int() -> int { effects += 1; 0 }
        fn main() {
            const values = [10, 20];
            try {
                if failed_bool() == touch() { io::println("wrong"); }
            } catch(error) { io::println(error.error_kind()); }
            try {
                if touch() == failed_bool() { io::println("wrong"); }
            } catch(error) { io::println(error.error_kind()); }
            try {
                if values[failed_index()] == touch_int() { io::println("wrong"); }
            } catch(error) { io::println(error.error_kind()); }
            io::println(effects);
        }
    "#),
        "Unordered\nUnordered\nUnordered\n1\n"
    );
}

#[test]
fn guard_error_is_an_error_result_instead_of_a_failed_pattern() {
    assert_eq!(
        run(r#"
        enum E { V }
        fn bad() { return "bad"; }
        fn main() {
            const value = E::V();
            const result = match value { E::V if bad() => 1, _ => 2 };
            io::println(result.error_kind());
            try { when value is E::V if bad() { io::println("wrong"); } }
            catch(e) { io::println(e.error_kind()); }
        }
    "#),
        "TypeMismatch\nTypeMismatch\n"
    );
}

#[test]
fn ranges_reject_zero_step_and_invalid_dynamic_bounds_without_hanging() {
    assert_eq!(
        run(r#"
        
        fn bad() { return "bad"; }
        fn work() {
            defer { io::println("cleanup"); }
            for i in 0..5 step 0 { io::println("wrong"); }
            io::println("wrong");
        }
        fn main() {
            const result = work();
            io::println(match result { Error::InvalidRangeStep => "zero", _ => "wrong" });
            try { for i in 0..bad() { io::println("wrong"); } }
            catch(e) { io::println(e.error_kind()); }
            for i in 3..0 step -1 { io::println(i); }
        }
    "#),
        "cleanup\nzero\nTypeMismatch\n3\n2\n1\n"
    );
}

#[test]
fn range_increment_overflow_is_catchable() {
    assert_eq!(
        run(r#"
        fn main() {
            try {
                for i in 9223372036854775806..9223372036854775807 step 2 { io::println("once"); }
            } catch(e) { io::println(e.error_kind()); }
        }
    "#),
        "once\nOverflow\n"
    );
}

#[test]
fn bigint_ranges_cross_fixed_width_limits_and_zip_with_collections() {
    assert_eq!(
        run(r#"
        fn exact(value: bigint) -> bigint { value }
        fn main() {
            for value in 18446744073709551615..18446744073709551618 {
                io::println(exact(value));
            }
            const start: bigint = -18446744073709551617;
            for value in start..start - 6 step -2, label in ["first", "second"] {
                io::println($"{label}: {value}");
            }
        }
    "#),
        "18446744073709551615\n18446744073709551616\n18446744073709551617\nfirst: -18446744073709551617\nsecond: -18446744073709551619\n"
    );
}

#[test]
fn bigint_ranges_check_dynamic_operands_and_propagate_errors() {
    assert_eq!(
        run(r#"
        fn opaque(value) { value }
        fn main() {
            const end = 3 as bigint;
            for value in opaque(1 as bigint)..end step opaque(1 as bigint) {
                io::println(value);
            }
            try { for value in 0..end step 0 { io::println("wrong"); } }
            catch(error) { io::println(error.error_kind()); }
            try { for value in opaque(0)..end { io::println("wrong"); } }
            catch(error) { io::println(error.error_kind()); }
            try { for value in end..Error::Unordered() { io::println("wrong"); } }
            catch(error) { io::println(error.error_kind()); }
        }
    "#),
        "1\n2\nInvalidRangeStep\nTypeMismatch\nUnordered\n"
    );
}

#[test]
fn bigint_range_context_applies_before_checking_literal_arithmetic() {
    assert_eq!(
        run(r#"
        fn main() {
            const end = 18446744073709551617;
            for value in 18446744073709551615 + (-1)..end
                step 18446744073709551615 + (-9223372036854775808) + (-9223372036854775806) {
                io::println(value);
            }
        }
    "#),
        "18446744073709551614\n18446744073709551615\n18446744073709551616\n"
    );
}

#[test]
fn enum_identity_cannot_be_forged_or_mutated_through_record_fields() {
    assert_eq!(
        run(r#"
        enum E { V(code: int) }
        fn opaque(value) { return value; }
        fn main() {
            var value = opaque(E::V(1));
            try { value.__tag__ = "other"; io::println("wrong"); }
            catch(e) { io::println(e.error_kind()); }
            io::println(match value { E::V(n) => n, _ => 0 });
            const record = { __tag__: "V" };
            io::println(match record { E::V(n) => 1, _ => 0 });
        }
    "#),
        "TypeMismatch\n1\n0\n"
    );
}

#[test]
fn known_enum_payload_mutation_and_invalid_enum_declarations_are_rejected() {
    for source in [
        "enum E { V(code: int) } fn main() { const e = E::V(1); e.code = 2; }",
        "enum E { V, V } fn main() {}",
        "enum E { V(a: int, a: int) } fn main() {}",
        "enum E { V(a: int = 1) } fn main() {}",
    ] {
        assert!(project::compile_source("enum.cog", source).is_err());
    }
}

#[test]
fn cleanup_uses_enclosing_handler_instead_of_a_nested_handler_it_predates() {
    assert_eq!(
        run(r#"
        fn work() {
            try {
                defer { io::println("cleanup"); const e = 1 / 0; io::println("wrong"); }
                try { return 7; } catch(inner) { io::println("wrong inner"); }
            } catch(outer) { io::println(outer.error_kind()); }
            return 10;
        }
        fn main() { io::println(work()); }
    "#),
        "cleanup\nDivisionByZero\n10\n"
    );
}

#[test]
fn first_error_is_preserved_if_a_cleanup_also_fails() {
    assert_eq!(
        run(r#"
        fn main() {
            try {
                defer { io::println("last"); }
                defer { io::println("cleanup"); const e = "bad" as int; io::println("wrong"); }
                const e = 1 / 0;
            } catch(e) { io::println(e.error_kind()); }
        }
    "#),
        "cleanup\nlast\nDivisionByZero\n"
    );
}

#[test]
fn displaying_bound_names_does_not_rewrite_original_source_or_paths() {
    let source = "fn main() { const domain: int = \"main\"; const bad = missing; }";
    let errors = project::compile_source("main.cog", source).unwrap_err();
    assert!(errors.contains(" --> main.cog:"), "{errors}");
    assert!(errors.contains(source), "{errors}");
    assert!(!errors.contains("main::main"), "{errors}");
    assert!(errors.contains("type mismatch"), "{errors}");
    assert!(errors.contains("missing"), "{errors}");
}

#[test]
fn writer_and_flush_failures_are_structured_catchable_errors() {
    struct FailingWriter {
        fail_write: bool,
    }
    impl std::io::Write for FailingWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.fail_write {
                Err(std::io::Error::other("output failure"))
            } else {
                Ok(bytes.len())
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("output failure"))
        }
    }
    let program = compile(
        r#"
        
        fn main() {
            try { io::println("test"); }
            catch(e) {
                return match e {
                    Error::IoWriteFailed(message) if message == "output failure" => 0,
                    _ => 1 / 0
                };
            }
            return 1 / 0;
        }
    "#,
    );
    for fail_write in [false, true] {
        interpreter::run_with(&program, &mut FailingWriter { fail_write }).unwrap();
    }
}

#[test]
fn denied_host_operations_consume_their_arguments_and_leave_one_error() {
    use cog::error::RuntimeError;
    for source in [
        "push 99\npush 1\ncall_native time::sleep",
        "push 99\npush \"unused\"\ncall_native process::shell",
        "push 99\npush 1\ncall_native entropy::bytes",
        "push 99\npush \"unused\"\narray 0\ncall_native process::run_sync",
    ] {
        let program = cog::parser::assemble(&format!("{source}\npop\npop\npop\nhalt")).unwrap();
        assert!(
            bytecode::encode(&program)
                .unwrap_err()
                .contains("underflow")
        );
        let result = interpreter::run_with_capabilities(
            &program,
            &mut Vec::new(),
            cog::runtime::VmCapabilities::restricted(),
        );
        assert!(
            matches!(result, Err(RuntimeError::StackUnderflow)),
            "{result:?}"
        );
    }
}

#[test]
fn try_in_a_callee_preserves_the_callers_operand_stack() {
    assert_eq!(
        run(r#"
        fn work(a, b) {
            return a + (try {
                defer { io::println("cleanup"); }
                b + (1 / 0)
            } catch(e) { 2 });
        }
        fn main() { io::println(100 + work(40, 3)); }
    "#),
        "cleanup\n142\n"
    );
}

#[test]
fn secondary_cleanup_failures_preserve_primary_error_and_run_nested_defers() {
    for failure in [
        "if bad() { io::println(\"wrong\"); }",
        "for i in 0..2 step 0 { io::println(\"wrong\"); }",
        "const failed = \"bad\" as int;",
    ] {
        let source = r#"
            fn bad() { return "bad"; }
            fn main() {
                try {
                    defer { io::println("remaining"); }
                    defer {
                        defer { io::println("nested"); }
                        io::println("secondary cleanup");
                        SECONDARY
                        io::println("wrong");
                    }
                    const failed = 1 / 0;
                } catch(e) { io::println(e.error_kind()); }
                io::println("after");
            }
        "#
        .replace("SECONDARY", failure);
        assert_eq!(
            run(&source),
            "secondary cleanup\nnested\nremaining\nDivisionByZero\nafter\n"
        );
    }
}

#[test]
fn error_return_from_a_condition_preserves_primary_error_during_cleanup() {
    assert_eq!(
        run(r#"
        fn bad() { return "bad"; }
        fn work() {
            defer { io::println("remaining"); }
            defer {
                defer { io::println("nested"); }
                const e = 1 / 0;
                io::println("wrong");
            }
            if bad() { io::println("wrong"); };
        }
        fn main() { const e = work(); io::println(e.error_kind()); }
    "#),
        "nested\nremaining\nTypeMismatch\n"
    );
}

#[test]
fn mixed_numeric_comparisons_preserve_integer_precision() {
    assert_eq!(
        run(r#"
        var check = 0;
        fn require(value) { check += 1; if !value { crash(check); } }
        fn main() {
            const n = 9007199254740993;
            const f = 9007199254740992.0;
            require(n != f); require(f != n);
            require(n > f); require(f < n);
            require(n >= f); require(f <= n);
            require(!(n == f)); require(!(f == n));
            require(!(n <= f)); require(!(f >= n));
            require(-n < -f); require(-f > -n);
            const high = "9223372036854775807" as int;
            const low = "-9223372036854775808" as int;
            require(high < 9223372036854775808.0);
            require(9223372036854775808.0 > high);
            require(low == -9223372036854775808.0);
            require(-9223372036854775808.0 == low);
            require(low > -9223372036854777856.0);
            require(0 == -0.0); require(-0.0 == 0);
            require(1 > 0.5); require(-1 < -0.5);
            require(1 < 1.5); require(-1 > -1.5);
            const nan = "NaN" as float;
            const inf = "inf" as float;
            require(1 != nan); require(nan != 1);
            require(!(1 == nan)); require(!(nan == 1));
            require(!(1 < nan)); require(!(1 > nan));
            require(!(1 <= nan)); require(!(1 >= nan));
            require(!(nan < 1)); require(!(nan > 1));
            require(!(nan <= 1)); require(!(nan >= 1));
            require(1 < inf); require(1 <= inf); require(!(1 > inf)); require(!(1 >= inf));
            require(1 > -inf); require(1 >= -inf); require(!(1 < -inf)); require(!(1 <= -inf));
            require(high < inf); require(inf > high);
            require(low > -inf); require(-inf < low);
            io::println("exact");
        }
    "#),
        "exact\n"
    );
}

#[test]
fn aggregate_equality_remains_a_recoverable_type_error() {
    assert_eq!(
        run(r#"
        fn main() {
            when [1] == [1] is Error::TypeMismatch(op) { io::println(op); }
            else { crash("array equality unexpectedly succeeded"); }
            when {x: 1} == {x: 1} is Error::TypeMismatch(op) { io::println(op); }
            else { crash("record equality unexpectedly succeeded"); }
        }
    "#),
        "eq\neq\n"
    );
}

#[test]
fn struct_equality_operators_call_the_eq_implementation() {
    assert_eq!(
        run(r#"
        use eq;
        struct Point { x: int, label: str }
        var calls = 0;
        extend Point with eq::Eq[Point] {
            fn equals(self, other: Point) -> bool {
                calls += 1;
                self.x == other.x
            }
        }
        fn main() {
            const a = Point(1, "a");
            io::println(a == Point(1, "b"));
            io::println(a == Point(2, "a"));
            io::println(a != Point(1, "b"));
            io::println(a != Point(2, "a"));
            io::println(a == a);
            io::println(calls);
        }
    "#),
        "true\nfalse\nfalse\ntrue\ntrue\n5\n"
    );
}

#[test]
fn struct_equality_evaluates_operands_once_from_left_to_right() {
    assert_eq!(
        run(r#"
        use eq;
        struct Id { value: int }
        extend Id with eq::Eq[Id] {
            fn equals(self, other: Id) -> bool {
                io::println($"equals {self.value} {other.value}");
                self.value == other.value
            }
        }
        fn make(value: int) -> Id { io::println($"make {value}"); Id(value) }
        fn main() {
            io::println(make(1) == make(2));
            io::println(make(3) != make(3));
        }
    "#),
        "make 1\nmake 2\nequals 1 2\nfalse\nmake 3\nmake 3\nequals 3 3\nfalse\n"
    );
}

#[test]
fn struct_equality_preserves_error_operands_without_calling_equals() {
    assert_eq!(
        run(r#"
        use eq;
        struct Id { value: int }
        extend Id with eq::Eq[Id] {
            fn equals(self, other: Id) -> bool { io::println("equals ran"); true }
        }
        fn valid(label: str) -> Id { io::println(label); Id(1) }
        fn missing(label: str) -> Id { io::println(label); Error::MissingKey() }
        fn overflow(label: str) -> Id { io::println(label); Error::Overflow() }
        fn report(result) { io::println(result.error_kind()); }
        fn main() {
            report(missing("a") == valid("b"));
            report(valid("c") == missing("d"));
            report(missing("e") != overflow("f"));
            report(overflow("g") != missing("h"));
        }
    "#),
        "a\nb\nMissingKey\nc\nd\nMissingKey\ne\nf\nMissingKey\ng\nh\nOverflow\n"
    );
}

#[test]
fn struct_equality_keeps_nil_comparisons() {
    assert_eq!(
        run(r#"
        use eq;
        struct Node { value: int, next: Node? = nil }
        extend Node with eq::Eq[Node] {
            fn equals(self, other: Node) -> bool { self.value == other.value }
        }
        fn main() {
            const leaf = Node(1);
            const chain = Node(2, leaf);
            io::println(leaf.next == leaf.next);
            io::println(leaf.next != leaf.next);
            io::println(leaf.next == chain.next);
            io::println(chain.next != leaf.next);
            io::println(chain.next == leaf);
            io::println(leaf == nil);
            io::println(nil != leaf);
        }
    "#),
        "true\nfalse\nfalse\ntrue\ntrue\nfalse\ntrue\n"
    );
}

#[test]
fn errors_raised_inside_equals_follow_method_call_semantics() {
    assert_eq!(
        run(r#"
        use eq;
        struct Id { value: int }
        extend Id with eq::Eq[Id] {
            fn equals(self, other: Id) -> bool {
                const quotient = (self.value / other.value)!!;
                quotient == 1
            }
        }
        fn compare(a: Id, b: Id) -> bool {
            const result = a != b;
            io::println("compared");
            result
        }
        fn main() {
            when Id(1) == Id(0) is Error::DivisionByZero() { io::println("when"); }
            else { crash("expected an error"); }
            io::println((Id(1) == Id(0)) ?! true);
            when compare(Id(1), Id(0)) is Error::DivisionByZero() { io::println("propagated"); }
            else { crash("expected an error"); }
            try { const ignored = Id(1) == Id(0); io::println("skipped"); }
            catch(error) { io::println(error.error_kind()); }
            io::println(compare(Id(2), Id(2)));
        }
    "#),
        "when\ntrue\npropagated\nDivisionByZero\ncompared\nfalse\n"
    );
}

#[test]
fn struct_equality_composes_with_conditions_globals_defaults_and_cleanup() {
    assert_eq!(
        run(r#"
        use eq;
        struct Id { value: int }
        extend Id with eq::Eq[Id] {
            fn equals(self, other: Id) -> bool { self.value == other.value }
        }
        const SAME = Id(1) == Id(1);
        fn check(a: Id, b: Id = Id(4), same: bool = Id(4) == Id(4)) -> bool {
            defer { io::println(a != b); }
            if a == b && same { return true; }
            false
        }
        fn main() {
            io::println(SAME);
            io::println(check(Id(4)));
            io::println(check(Id(5)));
        }
    "#),
        "true\nfalse\ntrue\ntrue\nfalse\n"
    );
}

#[test]
fn comparisons_with_dynamic_operands_keep_runtime_equality() {
    assert_eq!(
        run(r#"
        use eq;
        struct Id { value: int }
        extend Id with eq::Eq[Id] {
            fn equals(self, other: Id) -> bool { true }
        }
        fn same(a, b) { a == b }
        fn main() {
            when same(Id(1), Id(1)) is Error::TypeMismatch(op) { io::println(op); }
            else { crash("dynamic struct equality unexpectedly succeeded"); }
            io::println(same(Id(1), 1));
            io::println(Id(1) == 1);
        }
    "#),
        "eq\nfalse\nfalse\n"
    );
}

fn compile_error(source: &str) -> String {
    let source = format!("@!include(\"std\") use io; {source}");
    project::compile_source("equality.cog", &source).unwrap_err()
}

#[test]
fn struct_equality_without_an_implementation_is_a_compile_error() {
    for (source, operator) in [
        (
            "struct Point { x: int } fn main() { Point(1) == Point(1); }",
            "==",
        ),
        (
            "use eq; struct Point { x: int }
             fn main() { var a = Point(1); const same = a != a; }",
            "!=",
        ),
    ] {
        let error = compile_error(source);
        assert!(
            error.contains(&format!(
                "type `Point` does not implement `eq::Eq[Point]` required by `{operator}`"
            )),
            "{error}"
        );
        assert!(error.contains("extend Point with eq::Eq[Point]"), "{error}");
    }
}

#[test]
fn comparing_different_struct_types_is_a_compile_error() {
    let error = compile_error(
        "use eq;
         struct Left { x: int } struct Right { x: int }
         extend Left with eq::Eq[Left] { fn equals(self, other: Left) -> bool { true } }
         fn main() { Left(1) == Right(1); }",
    );
    assert!(
        error.contains("cannot compare different struct types `Left` and `Right` with `==`"),
        "{error}"
    );
}

#[test]
fn a_mutating_equals_requires_writable_operands() {
    let source = |binding: &str| {
        format!(
            "use eq;
             struct Counter {{ seen: int }}
             extend Counter with eq::Eq[Counter] {{
                 fn equals(self, other: Counter) -> bool {{ other.seen += 1; true }}
             }}
             fn main() {{
                 const a = Counter(0);
                 {binding} b = Counter(0);
                 a == b;
                 io::println(b.seen);
             }}"
        )
    };
    let error = compile_error(&source("const"));
    assert!(error.contains("const/read-only"), "{error}");
    assert_eq!(run(&source("var")), "1\n");
}

const SHIFT_CASES: &str = r#"
fn shl(value, amount) { value << amount }
fn shr(value, amount) { value >> amount }
fn show(value) { io::println($"{value.error_kind()} {value ?! 0}"); }
fn main() {
    show(shl(1, 0));
    show(shl(1, 62));
    show(shl(1, 63));
    show(shl(-1, 63));
    show(shl(3, 62));
    show(shl(-3, 62));
    show(shr(-5, 1));
    show(shr(-1, 63));
    show(shr(-9223372036854775807 - 1, 63));
    show(shl(5, -1));
    show(shr(5, -1));
    show(shl(5, 64));
    show(shr(5, 64));
    show(shl(1, 3 as uint));
    show(shr(1, 18446744073709551615));
    show(shl(1 as uint, 63));
    show(shl(3 as uint, 63));
    show(shr(18446744073709551615, 63));
    show(shr(1 as uint, -1));
    show(shl(1 as bigint, 100));
    show(shl(-3 as bigint, 2 as uint));
    show(shr(-5 as bigint, 1));
    show(shr(-5 as bigint, 1000));
    show(shr(5 as bigint, 18446744073709551615));
    show(shl(0 as bigint, 9223372036854775807));
    show(shl(1 as bigint, -1));
    show(shr(1 as bigint, -1));
    show(shl(1 as bigint, 9223372036854775807));
    show(shl(1.5, 1));
    show(shl(1, 1.5));
    show(shl(1, 1 as bigint));
}
"#;

const SHIFT_RESULTS: &str = "ok 1\nok 4611686018427387904\nOverflow 0\n\
ok -9223372036854775808\nOverflow 0\nOverflow 0\nok -3\nok -1\nok -1\n\
InvalidArgument 0\nInvalidArgument 0\nInvalidArgument 0\nInvalidArgument 0\nok 8\n\
InvalidArgument 0\nok 9223372036854775808\nOverflow 0\nok 1\nInvalidArgument 0\n\
ok 1267650600228229401496703205376\nok -12\nok -3\nok -1\nok 0\nok 0\n\
InvalidArgument 0\nInvalidArgument 0\nResourceLimit 0\n\
TypeMismatch 0\nTypeMismatch 0\nTypeMismatch 0\n";

#[test]
fn integer_shifts_check_amounts_and_lost_bits_for_every_integer_type() {
    assert_eq!(run(SHIFT_CASES), SHIFT_RESULTS);
}

#[test]
fn bigint_shifts_respect_the_numeric_digit_limit() {
    let program = compile(
        "fn shl(value, amount) { value << amount } \
         fn main() { io::println(shl(1 as bigint, 40).error_kind()); \
         io::println(shl(1 as bigint, 400).error_kind()); \
         const wide = 18446744073709551616; \
         io::println((wide << 40).error_kind()); \
         io::println((wide << 400).error_kind()); }",
    );
    let mut output = Vec::new();
    let mut context =
        cog::runtime::RuntimeContext::new(&mut output, cog::runtime::VmCapabilities::default());
    context.limits.max_numeric_digits = Some(50);
    interpreter::run_with_context(&program, &mut context).unwrap();
    drop(context);
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "ok\nResourceLimit\nok\nResourceLimit\n"
    );
}

#[test]
fn shifts_bind_between_additive_and_comparison_operators() {
    assert_eq!(
        run(r#"
        fn main() {
            io::println(1 << 2 + 1);
            io::println(64 >> 1 * 2);
            io::println(1 << 3 > 7);
            io::println(256 >> 2 >> 1);
        }
    "#),
        "8\n16\ntrue\n32\n"
    );
}

#[test]
fn shift_compound_assignment_evaluates_target_once_and_preserves_errors() {
    assert_eq!(
        run(r#"
        var values = [10, -9];
        fn receiver() { io::println("receiver"); return values; }
        fn index(at: int) { io::println("index"); return at; }
        fn rhs(amount: int) { io::println("rhs"); return amount; }
        fn main() {
            receiver()[index(0)] <<= rhs(3);
            receiver()[index(1)] >>= rhs(1);
            io::println(values);
            var unsigned: uint = 1;
            unsigned <<= 63;
            io::println(unsigned);
            unsigned >>= 62;
            io::println(unsigned);
            var value = 1;
            value <<= 64;
            io::println(value.error_kind());
            value <<= 1;
            io::println(value.error_kind());
        }
    "#),
        "receiver\nindex\nrhs\nreceiver\nindex\nrhs\n[80, -5]\n\
         9223372036854775808\n2\nInvalidArgument\nInvalidArgument\n"
    );
}

#[test]
fn comptime_shifts_match_runtime_shifts() {
    assert_eq!(
        run(r#"
        fn table(seed: int, amount: int) -> int {
            if amount == 50 { return 0; }
            (seed << amount) % 1000003 + (seed >> amount) % 1000003 + table(seed, amount + 1)
        }
        @comptime fn comptime_table(seed: int, amount: int) -> int {
            if amount == 50 { return 0; }
            (seed << amount) % 1000003 + (seed >> amount) % 1000003 + comptime_table(seed, amount + 1)
        }
        @comptime const POSITIVE: int = comptime_table(12345, 40);
        @comptime const NEGATIVE: int = comptime_table(-777, 40);
        fn main() {
            io::println(POSITIVE == table(12345, 40));
            io::println(NEGATIVE == table(-777, 40));
            io::println((1 << 64).error_kind());
            io::println((1 << 63).error_kind());
        }
    "#),
        "true\ntrue\nInvalidArgument\nOverflow\n"
    );
}

#[test]
fn shift_operators_reject_arrays_and_name_the_array_methods() {
    for (body, method) in [
        ("var values = [1]; values << 2;", "array.append(value)"),
        ("var values = [1]; 0 >> values;", "array.prepend(value)"),
        (
            "var values: int[] = []; values >> 1;",
            "array.prepend(value)",
        ),
    ] {
        let error = compile_error(&format!("fn main() {{ {body} }}"));
        assert!(error.contains("E2002"), "{error}");
        assert!(error.contains(method), "{error}");
    }
    let error = compile_error("fn main() { io::println(1.5 << 1); }");
    assert!(error.contains("invalid operands float and int"), "{error}");
    let error = compile_error("fn main() { io::println(1 << (1 as bigint)); }");
    assert!(error.contains("invalid operands int and bigint"), "{error}");
    let error = compile_error("fn main() { const value = 1; value <<= 1; }");
    assert!(error.contains("cannot assign to const"), "{error}");
}
