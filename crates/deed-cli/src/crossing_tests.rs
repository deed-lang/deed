use super::*;
use deed_codegen::adapter::{CaseCross, Cross};
use deed_mir::{Field, Layout, Program, Ty, Variant};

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

fn choice(name: &str, variants: Vec<(&str, Vec<(&str, Ty)>)>) -> Layout {
    Layout {
        name: name.to_string(),
        choice: true,
        variants: variants
            .into_iter()
            .map(|(case, fields)| Variant {
                name: case.to_string(),
                fields: fields
                    .into_iter()
                    .map(|(name, ty)| Field {
                        name: name.to_string(),
                        ty,
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Every value type crosses, and the two non-values at a boundary are
/// refused wherever they sit.
///
/// `crates/deed-codegen/component.mjs` calls the result through a real
/// component runtime, but it runs under Node and the mutation gate does not,
/// so the mapping needs saying here too.
#[test]
fn values_cross_and_capabilities_are_refused_however_deep() {
    let mut program = Program::new();
    let point = program.add_layout(record("SimplePoint", vec![("x", Ty::Int), ("y", Ty::Bool)]));
    let shape = program.add_layout(choice(
        "Shape",
        vec![
            ("Dot", vec![]),
            ("Circle", vec![("radius", Ty::Int)]),
            ("Rect", vec![("x", Ty::Int), ("y", Ty::Int)]),
        ],
    ));
    let holder = program.add_layout(record("Holder", vec![("dir", Ty::Capability)]));
    let names = HashMap::new();

    assert_eq!(crossing(&Ty::Bool, &program, &names), Some(Cross::Bool));
    assert_eq!(crossing(&Ty::Int, &program, &names), Some(Cross::Signed64));
    assert_eq!(crossing(&Ty::Str, &program, &names), Some(Cross::Text));
    assert_eq!(
        crossing(&Ty::List(Box::new(Ty::Int)), &program, &names),
        Some(Cross::List(Box::new(Cross::Signed64)))
    );
    assert_eq!(
        crossing(&Ty::List(Box::new(Ty::Str)), &program, &names),
        Some(Cross::List(Box::new(Cross::Text)))
    );
    assert_eq!(
        crossing(&Ty::List(Box::new(Ty::Bool)), &program, &names),
        Some(Cross::List(Box::new(Cross::Bool)))
    );
    assert_eq!(
        crossing(&Ty::Aggregate(point), &program, &names),
        Some(Cross::Record {
            name: "simplepoint".to_string(),
            fields: vec![
                ("x".to_string(), Cross::Signed64),
                ("y".to_string(), Cross::Bool),
            ],
        })
    );
    assert_eq!(
        crossing(&Ty::Aggregate(shape), &program, &names),
        Some(Cross::Variant {
            name: "shape".to_string(),
            cases: vec![
                CaseCross {
                    name: "dot".to_string(),
                    fields: vec![],
                },
                CaseCross {
                    name: "circle".to_string(),
                    fields: vec![("radius".to_string(), Cross::Signed64)],
                },
                CaseCross {
                    name: "rect".to_string(),
                    fields: vec![
                        ("x".to_string(), Cross::Signed64),
                        ("y".to_string(), Cross::Signed64),
                    ],
                },
            ],
        })
    );

    assert_eq!(crossing(&Ty::Capability, &program, &names), None);
    assert_eq!(crossing(&Ty::Unit, &program, &names), None);
    assert_eq!(crossing(&Ty::Closure, &program, &names), None);
    assert_eq!(
        crossing(&Ty::List(Box::new(Ty::Capability)), &program, &names),
        None
    );
    assert_eq!(
        crossing(&Ty::Aggregate(holder), &program, &names),
        None,
        "a record hiding a capability is refused"
    );
}

/// A layout name assigned by the WIT generator wins over the raw MIR name,
/// so a component type and its `.wit` agree on the name of a generic copy.
#[test]
fn the_assigned_wit_name_is_the_one_the_component_uses() {
    let mut program = Program::new();
    let pair = program.add_layout(record("Pair<Int, Str>", vec![("left", Ty::Int)]));
    let mut names = HashMap::new();
    names.insert(pair, "pair-int-str-2".to_string());

    assert_eq!(
        crossing(&Ty::Aggregate(pair), &program, &names),
        Some(Cross::Record {
            name: "pair-int-str-2".to_string(),
            fields: vec![("left".to_string(), Cross::Signed64)],
        })
    );
}
