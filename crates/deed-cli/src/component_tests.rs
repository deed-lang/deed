use super::*;
use deed_mir::{Field, Function, Layout, Program, Ty, Variant};

fn all_functions(program: &Program) -> Vec<&Function> {
    program.functions.iter().collect()
}

fn record(name: &str, fields: Vec<(&str, Ty)>) -> Layout {
    Layout {
        name: name.to_string(),
        choice: false,
        variants: vec![Variant {
            name: name.to_string(),
            fields: fields
                .into_iter()
                .map(|(name, ty)| Field {
                    name: name.to_string(),
                    ty,
                })
                .collect(),
        }],
    }
}

/// What a component refuses to take across the boundary, and why.
///
/// This used to be a list written here, and it did not look inside a
/// record: `record Holder { dir: Dir }` went past it and reached the
/// `unreachable!` in `to_wit_type`, so the compiler panicked on the one
/// shape `design/04-capabilities.md` rests on being impossible. The
/// answer comes from the canonical ABI now, which walks fields and
/// variants because a host has to know how to read them.
#[test]
fn what_cannot_cross_the_boundary_is_refused_however_deep_it_is() {
    let mut program = Program::new();
    let holder = program.add_layout(record("Holder", vec![("dir", Ty::Capability)]));
    let boxed = program.add_layout(record("Boxed", vec![("inner", Ty::Aggregate(holder))]));

    assert_eq!(
        wit_incompatible(&Ty::Closure, &program).as_deref(),
        Some("closures cannot cross a component boundary")
    );
    assert!(wit_incompatible(&Ty::Capability, &program).is_some());

    // A list of them, and a list of a list of them.
    assert!(wit_incompatible(&Ty::List(Box::new(Ty::Closure)), &program).is_some());
    assert!(
        wit_incompatible(
            &Ty::List(Box::new(Ty::List(Box::new(Ty::Closure)))),
            &program
        )
        .is_some()
    );

    // A record holding one, and a record holding a record holding one.
    // Neither of these was refused before, and the second is the one a
    // hand-written list is least likely to remember.
    assert!(wit_incompatible(&Ty::Aggregate(holder), &program).is_some());
    assert!(wit_incompatible(&Ty::Aggregate(boxed), &program).is_some());

    // And what does cross still crosses.
    assert_eq!(
        wit_incompatible(&Ty::List(Box::new(Ty::Int)), &program),
        None
    );
    assert_eq!(wit_incompatible(&Ty::Str, &program), None);
}

#[test]
fn generated_wit_has_an_exact_nested_wire_interface() {
    let mut program = Program::new();
    let inner = program.add_layout(record("Inner_Record", vec![("flag_value", Ty::Bool)]));
    let outcome = program.add_layout(Layout {
        name: "Outcome_Type".to_string(),
        choice: true,
        variants: vec![
            Variant {
                name: "None".to_string(),
                fields: vec![],
            },
            Variant {
                name: "One".to_string(),
                fields: vec![Field {
                    name: "value".to_string(),
                    ty: Ty::Int,
                }],
            },
            Variant {
                name: "Pair".to_string(),
                fields: vec![
                    Field {
                        name: "text_value".to_string(),
                        ty: Ty::Str,
                    },
                    Field {
                        name: "inner".to_string(),
                        ty: Ty::Aggregate(inner),
                    },
                ],
            },
        ],
    });
    let outer = program.add_layout(record(
        "Outer_Record",
        vec![
            ("nested", Ty::Aggregate(inner)),
            ("outcomes", Ty::List(Box::new(Ty::Aggregate(outcome)))),
        ],
    ));
    program.add_function(Function::new(
        "do_work",
        vec![Ty::Aggregate(outer), Ty::Unit],
        Ty::Aggregate(outcome),
    ));
    program.add_function(Function::new("ping", vec![], Ty::Unit));

    let mut needed = Vec::new();
    collect_layouts(&Ty::Aggregate(outer), &program, &mut needed);
    collect_layouts(&Ty::Aggregate(outcome), &program, &mut needed);
    assert_eq!(needed, [inner, outcome, outer]);

    assert_eq!(
        generate_wit("demo-module", &program, &all_functions(&program)),
        concat!(
            "package deed:demo-module;\n",
            "\n",
            "record inner-record {\n",
            "    flag-value: bool,\n",
            "}\n",
            "\n",
            "record outcome-type-pair {\n",
            "    text-value: string,\n",
            "    inner: inner-record,\n",
            "}\n",
            "variant outcome-type {\n",
            "    none,\n",
            "    one(s64),\n",
            "    pair(outcome-type-pair),\n",
            "}\n",
            "\n",
            "record outer-record {\n",
            "    nested: inner-record,\n",
            "    outcomes: list<outcome-type>,\n",
            "}\n",
            "\n",
            "world component {\n",
            "    export do-work: func(p0: outer-record) -> outcome-type;\n",
            "    export ping: func();\n",
            "}\n",
        )
    );
}

#[test]
fn one_variant_with_a_different_name_is_still_a_choice() {
    let mut program = Program::new();
    let only = program.add_layout(Layout {
        name: "Solo_Choice".to_string(),
        choice: true,
        variants: vec![Variant {
            name: "Only".to_string(),
            fields: vec![Field {
                name: "value".to_string(),
                ty: Ty::Int,
            }],
        }],
    });
    program.add_function(Function::new(
        "choose",
        vec![Ty::Aggregate(only)],
        Ty::Aggregate(only),
    ));

    assert_eq!(
        generate_wit("solo", &program, &all_functions(&program)),
        concat!(
            "package deed:solo;\n",
            "\n",
            "variant solo-choice {\n",
            "    only(s64),\n",
            "}\n",
            "\n",
            "world component {\n",
            "    export choose: func(p0: solo-choice) -> solo-choice;\n",
            "}\n",
        )
    );
}

#[test]
fn instantiated_generic_layouts_are_records_with_valid_unique_names() {
    let mut program = Program::new();
    let pair = program.add_layout(Layout {
        name: "Pair<Int, Str>".to_string(),
        choice: false,
        variants: vec![Variant {
            name: "Pair".to_string(),
            fields: vec![
                Field {
                    name: "left".to_string(),
                    ty: Ty::Int,
                },
                Field {
                    name: "right".to_string(),
                    ty: Ty::Str,
                },
            ],
        }],
    });
    let result = program.add_layout(Layout {
        name: "Result<Int, Str>".to_string(),
        choice: true,
        variants: vec![
            Variant {
                name: "ok".to_string(),
                fields: vec![Field {
                    name: "value".to_string(),
                    ty: Ty::Int,
                }],
            },
            Variant {
                name: "err".to_string(),
                fields: vec![Field {
                    name: "value".to_string(),
                    ty: Ty::Str,
                }],
            },
        ],
    });
    program.add_function(Function::new(
        "keep",
        vec![Ty::Aggregate(pair), Ty::Aggregate(result)],
        Ty::Aggregate(pair),
    ));

    let wit = generate_wit("generic", &program, &all_functions(&program));
    assert_eq!(
        wit,
        concat!(
            "package deed:generic;\n",
            "\n",
            "record pair-int-str {\n",
            "    left: s64,\n",
            "    right: string,\n",
            "}\n",
            "\n",
            "variant result-int-str {\n",
            "    ok(s64),\n",
            "    err(string),\n",
            "}\n",
            "\n",
            "world component {\n",
            "    export keep: func(p0: pair-int-str, p1: result-int-str) -> pair-int-str;\n",
            "}\n",
        )
    );
}

#[test]
fn colliding_instantiated_layout_names_stay_distinct_inside_lists() {
    let mut program = Program::new();
    let first = program.add_layout(record("Pair<Int, Str>", vec![("left", Ty::Int)]));
    let second = program.add_layout(record("pair_int_str", vec![("middle", Ty::Str)]));
    let third = program.add_layout(record("Pair_Int_Str", vec![("right", Ty::Bool)]));
    program.add_function(Function::new(
        "keep",
        vec![
            Ty::List(Box::new(Ty::Aggregate(first))),
            Ty::Aggregate(second),
        ],
        Ty::List(Box::new(Ty::Aggregate(third))),
    ));

    let wit = generate_wit("collide", &program, &all_functions(&program));
    assert_eq!(
        wit,
        concat!(
            "package deed:collide;\n",
            "\n",
            "record pair-int-str {\n",
            "    left: s64,\n",
            "}\n",
            "\n",
            "record pair-int-str-2 {\n",
            "    middle: string,\n",
            "}\n",
            "\n",
            "record pair-int-str-3 {\n",
            "    right: bool,\n",
            "}\n",
            "\n",
            "world component {\n",
            "    export keep: func(p0: list<pair-int-str>, p1: pair-int-str-2) -> list<pair-int-str-3>;\n",
            "}\n",
        )
    );
}

/// A component says what it needs before it says what it offers.
///
/// The failure this replaces was silent: a world listing only exports
/// cannot be wrong, because it never claims anything, and the module it
/// described had no import section at all and trapped when the export was
/// called. See issue #912.
#[test]
fn an_effect_nothing_handles_is_an_import_in_the_world() {
    let mut program = Program::new();
    let effect = program.add_effect(deed_mir::Effect {
        name: "Random".to_string(),
        operations: vec!["roll".to_string()],
        interface: None,
    });
    let mut pick = Function::new("pick", vec![Ty::Int], Ty::Int);
    pick.body = deed_mir::Block {
        stmts: Vec::new(),
        value: deed_mir::Expr::Perform {
            effect,
            operation: 0,
            args: vec![deed_mir::Expr::Local(deed_mir::Local(0))],
            ret: Box::new(Ty::Int),
        },
    };
    program.add_function(pick);

    assert_eq!(
        generate_wit("guess", &program, &all_functions(&program)),
        concat!(
            "package deed:guess;\n",
            "\n",
            "world component {\n",
            "    import deed:random.roll;\n",
            "    export pick: func(p0: s64) -> s64;\n",
            "}\n",
        )
    );
}

/// The name an effect gives is the name the host is asked for, which is
/// the whole reason to be able to write one: an interface somebody else
/// defined does not live under `deed:`.
#[test]
fn the_interface_an_effect_names_is_the_one_imported() {
    let mut program = Program::new();
    let effect = program.add_effect(deed_mir::Effect {
        name: "Random".to_string(),
        operations: vec!["roll".to_string()],
        interface: Some("wasi:random/random".to_string()),
    });
    let mut pick = Function::new("pick", vec![Ty::Int], Ty::Int);
    pick.body = deed_mir::Block {
        stmts: Vec::new(),
        value: deed_mir::Expr::Perform {
            effect,
            operation: 0,
            args: vec![deed_mir::Expr::Local(deed_mir::Local(0))],
            ret: Box::new(Ty::Int),
        },
    };
    program.add_function(pick);

    let wit = generate_wit("guess", &program, &all_functions(&program));
    assert!(
        wit.contains("    import wasi:random/random.roll;\n"),
        "{wit}"
    );
    assert!(!wit.contains("deed:random"), "{wit}");
}
