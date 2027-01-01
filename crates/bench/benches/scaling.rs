//! Checks that a constant amount of guest work takes constant time, whatever else the store holds.
//!
//! Every probe runs against every kind of population, once with a few elements and once with many.
//! A probe that slows down does work that depends on the size of the population. Probes always use
//! the same objects, so data caches do not explain a difference.
//!
//! The setup cost of each population is also checked: it should grow linearly.

use std::fmt::Write;
use std::hint::black_box;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use tinywasm::{FunctionTyped, ModuleInstance, Store};

const SMALL: usize = 16;
const PROBE_ITERATIONS: i32 = 20_000;
const SAMPLES: usize = 15;
/// How much slower a probe may get.
const MAX_PROBE_GROWTH: f64 = 1.35;
/// How much more than its share of the elements the setup of a larger population may cost.
const MAX_SETUP_GROWTH: f64 = 3.0;

struct Population {
    name: &'static str,
    large: usize,
    /// Writes the module fields and the body of the function that fills the population.
    write: fn(usize, &mut String, &mut String),
}

const POPULATIONS: &[Population] = &[
    Population {
        name: "live objects",
        large: 200_000,
        write: |count, fields, setup| {
            fields.push_str("(type $node (struct (field (ref null $node))))\n(global $list (mut (ref null $node)) (ref.null $node))\n");
            repeat(setup, count, "(global.set $list (struct.new $node (global.get $list)))");
        },
    },
    Population {
        name: "types",
        large: 4_000,
        write: |count, fields, _| {
            for index in 0..count {
                // The bits of the index select the fields, so every type is distinct.
                let types = (0..12).map(|bit| if index >> bit & 1 == 0 { " i32" } else { " i64" }).collect::<String>();
                writeln!(fields, "(type (struct (field{types})))").unwrap();
            }
        },
    },
    Population {
        name: "function types",
        large: 4_000,
        write: |count, fields, _| {
            for index in 0..count {
                let types = (0..12).map(|bit| if index >> bit & 1 == 0 { " i32" } else { " i64" }).collect::<String>();
                writeln!(fields, "(type (func (param{types} f32)))").unwrap();
            }
        },
    },
    Population {
        name: "functions",
        large: 20_000,
        write: |count, fields, _| (0..count).for_each(|_| fields.push_str("(func)\n")),
    },
    Population {
        name: "globals",
        large: 20_000,
        write: |count, fields, _| (0..count).for_each(|_| fields.push_str("(global i32 (i32.const 1))\n")),
    },
    Population {
        name: "exports",
        large: 20_000,
        write: |count, fields, _| {
            (0..count).for_each(|index| writeln!(fields, "(export \"unused{index}\" (func $callee))").unwrap());
        },
    },
    Population {
        name: "data segments",
        large: 20_000,
        write: |count, fields, _| (0..count).for_each(|_| fields.push_str("(data (i32.const 64) \"a\")\n")),
    },
    Population {
        name: "table elements",
        large: 200_000,
        write: |count, fields, _| writeln!(fields, "(table {count} funcref (ref.func $callee))").unwrap(),
    },
    Population {
        name: "memory pages",
        large: 512,
        write: |count, fields, setup| {
            writeln!(fields, "(memory $pages {count})").unwrap();
            writeln!(setup, "(memory.fill $pages (i32.const 0) (i32.const 1) (i32.const {}))", count * 65_536).unwrap();
        },
    },
];

/// Expressions of type `i32`. Setup of the objects they use is in [`module`].
const PROBES: &[(&str, &str)] = &[
    ("call", "(call $callee (local.get $value))"),
    ("call_indirect", "(call_indirect $functions (type $callee) (local.get $value) (i32.const 0))"),
    ("call_indirect subtype", "(call_indirect $functions (type $open) (local.get $value) (i32.const 1))"),
    ("call_ref", "(call_ref $callee (local.get $value) (ref.func $callee))"),
    ("struct.get", "(struct.get $object 0 (global.get $object))"),
    ("struct.set", "(struct.set $object 0 (global.get $object) (local.get $value)) (i32.const 0)"),
    ("struct.set reference", "(struct.set $object 1 (global.get $object) (global.get $object)) (i32.const 0)"),
    ("struct.new", "(struct.get $object 0 (struct.new $object (local.get $value) (ref.null $object)))"),
    ("array.get", "(array.get $array (global.get $array) (i32.const 1))"),
    ("ref.test", "(ref.test (ref $object) (global.get $any))"),
    ("ref.eq", "(ref.eq (global.get $any) (global.get $object))"),
    ("table.get", "(ref.is_null (table.get $functions (i32.const 0)))"),
    ("global.get", "(global.get $number)"),
    ("i32.load", "(i32.load (i32.const 0))"),
    ("memory.size", "(memory.size)"),
    (
        "throw",
        "(block $caught (result i32) (try_table (catch $tag $caught) (throw $tag (local.get $value))) (unreachable))",
    ),
];

fn repeat(setup: &mut String, count: usize, body: &str) {
    writeln!(setup, "(local.set $count (i32.const {count}))").unwrap();
    writeln!(setup, "(loop $more {body} (br_if $more (local.tee $count (i32.sub (local.get $count) (i32.const 1)))))")
        .unwrap();
}

fn module(population: &Population, count: usize) -> Vec<u8> {
    let (mut fields, mut setup) = (String::new(), String::new());
    (population.write)(count, &mut fields, &mut setup);
    let mut wat = String::from(
        r#"(module
        (memory 1)
        (type $callee (func (param i32) (result i32)))
        (type $open (sub (func (param i32) (result i32))))
        (type $closed (sub $open (func (param i32) (result i32))))
        (type $object (struct (field (mut i32)) (field (mut (ref null $object)))))
        (type $array (array (mut i32)))
        (tag $tag (param i32))
        (table $functions funcref (elem $callee $closed))
        (global $number (mut i32) (i32.const 1))
        (global $object (mut (ref null $object)) (ref.null $object))
        (global $any (mut eqref) (ref.null eq))
        (global $array (mut (ref null $array)) (ref.null $array))
        (func $callee (type $callee) (local.get 0))
        (func $closed (type $closed) (local.get 0))
    "#,
    );
    wat.push_str(&fields);
    // Surround the probed objects with the population.
    writeln!(wat, "(func $populate (local $count i32) {setup})").unwrap();
    wat.push_str(
        r#"(func (export "setup")
            (call $populate)
            (global.set $object (struct.new $object (i32.const 1) (ref.null $object)))
            (global.set $any (global.get $object))
            (global.set $array (array.new $array (i32.const 1) (i32.const 4)))
            (call $populate))
    "#,
    );
    for (index, (_, body)) in PROBES.iter().enumerate() {
        writeln!(wat, "(func (export \"probe{index}\") (param $n i32) (result i32) (local $value i32)").unwrap();
        writeln!(wat, "(loop $more (local.set $value {body})").unwrap();
        wat.push_str("(br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1))))) (local.get $value))\n");
    }
    wat.push(')');
    wat::parse_str(&wat).expect("valid population")
}

/// Parses, instantiates and fills a population.
fn set_up(wasm: &[u8]) -> (Store, ModuleInstance) {
    let mut store = Store::default();
    let module = tinywasm::parse_bytes(wasm).expect("parse population");
    let instance = ModuleInstance::instantiate(&mut store, &module, None).expect("instantiate population");
    instance.func::<(), ()>(&store, "setup").expect("export").call(&mut store, ()).expect("fill population");
    (store, instance)
}

fn time(mut run: impl FnMut()) -> Duration {
    let start = Instant::now();
    run();
    start.elapsed()
}

fn main() -> ExitCode {
    let mut failures = 0;
    let mut report = |what: &str, population: &str, growth: f64, limit: f64| {
        let failed = growth > limit;
        failures += failed as usize;
        println!("{} {growth:6.2}x  {what} with more {population}", if failed { "FAIL" } else { "ok  " });
    };

    for population in POPULATIONS {
        let sizes = [SMALL, population.large / 8, population.large];
        let wasm = sizes.map(|count| module(population, count));

        let [_, medium, large] =
            wasm.each_ref().map(|wasm| (0..3).map(|_| time(|| drop(black_box(set_up(wasm))))).min().unwrap());
        report("setup", population.name, large.as_secs_f64() / medium.as_secs_f64() / 8.0, MAX_SETUP_GROWTH);

        let mut stores = [&wasm[0], &wasm[2]].map(|wasm| set_up(wasm));
        for (index, (name, _)) in PROBES.iter().enumerate() {
            let probes: [FunctionTyped<i32, i32>; 2] = std::array::from_fn(|size| {
                let (store, instance) = &stores[size];
                instance.func(store, &format!("probe{index}")).expect("export")
            });
            let mut best = [Duration::MAX; 2];
            // Alternate between the sizes so that both see the same noise.
            for _ in 0..SAMPLES {
                for (size, probe) in probes.iter().enumerate() {
                    let store = &mut stores[size].0;
                    let sample = time(|| _ = black_box(probe.call(store, PROBE_ITERATIONS).expect("probe")));
                    best[size] = best[size].min(sample);
                }
            }
            report(name, population.name, best[1].as_secs_f64() / best[0].as_secs_f64(), MAX_PROBE_GROWTH);
        }
    }

    println!("{failures} costs grow with the size of an unrelated population");
    if failures == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
