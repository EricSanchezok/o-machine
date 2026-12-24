// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compile only on the producer. Clients run a fresh, import-free instance for
//! each interaction. Meter the entire interpreter, including its built-ins.

use crate::contract::{AnswerError, AnswerResult, MAX_PROGRAM_BYTES, invalid};
use flate2::read::GzDecoder;
use std::{
    io::Read,
    sync::LazyLock,
    time::{Duration, Instant},
};
use wasmi::{CompilationMode, Config, Engine, Linker, Module, Store, TypedResumableCall};

static INTERPRETER: LazyLock<Option<Module>> = LazyLock::new(|| {
    let mut config = Config::default();
    config
        .consume_fuel(true)
        .compilation_mode(CompilationMode::Eager);
    let engine = Engine::new(&config);
    let mut bytes = Vec::new();
    GzDecoder::new(&include_bytes!("../sandbox/quickjs.wasm.gz")[..])
        .take(1024 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    let module = Module::new(&engine, &bytes[..]).ok()?;
    module.imports().next().is_none().then_some(module)
});

const DEADLINE: Duration = Duration::from_millis(75);
const FUEL_SLICE: u64 = 250_000;
const MAX_FUEL: u64 = 500_000_000;
const INPUT_CAPACITY: usize = 1200 * 1024;

struct Guest {
    store: Store<()>,
    memory: wasmi::Memory,
    input: usize,
    source: usize,
    process: wasmi::TypedFunc<(u32, u32), i32>,
}

impl Guest {
    // The fixed ABI and its bounds are defined in sandbox/guest.c. No WASI,
    // native callbacks, module loader, shared heap or pending job runner.
    fn new() -> Option<Self> {
        let module = INTERPRETER.as_ref()?;
        let mut store = Store::new(module.engine(), ());
        store.set_fuel(FUEL_SLICE).ok()?;
        let instance = Linker::new(module.engine())
            .instantiate_and_start(&mut store, module)
            .ok()?;
        let memory = instance.get_memory(&store, "memory")?;
        let mut address = |name| {
            let accessor = instance.get_typed_func::<(), u32>(&store, name).ok()?;
            Some(accessor.call(&mut store, ()).ok()? as usize)
        };
        let seed_ptr = address("seed_ptr")?;
        let source_ptr = address("source_ptr")?;
        let input_ptr = address("input_ptr")?;
        let mut seed = [0_u8; 64];
        getrandom::fill(&mut seed).ok()?;
        memory.write(&mut store, seed_ptr, &seed).ok()?;
        let process = instance
            .get_typed_func::<(u32, u32), i32>(&store, "process")
            .ok()?;
        Some(Self {
            store,
            memory,
            input: input_ptr,
            source: source_ptr,
            process,
        })
    }

    fn execute(&mut self, source: &str, input: &[u8]) -> Option<i32> {
        let deadline = Instant::now() + DEADLINE;
        self.memory
            .write(&mut self.store, self.source, source.as_bytes())
            .ok()?;
        self.memory.write(&mut self.store, self.input, input).ok()?;
        let lengths = (source.len().try_into().ok()?, input.len().try_into().ok()?);
        let mut remaining = MAX_FUEL - FUEL_SLICE;
        let mut call = self.process.call_resumable(&mut self.store, lengths).ok()?;
        while Instant::now() < deadline {
            match call {
                TypedResumableCall::Finished(status) => return Some(status),
                TypedResumableCall::OutOfFuel(pending) => {
                    let slice = FUEL_SLICE.max(pending.required_fuel());
                    remaining = remaining.checked_sub(slice)?;
                    self.store.set_fuel(slice).ok()?;
                    call = pending.resume(&mut self.store).ok()?;
                }
                TypedResumableCall::HostTrap(_) => return None,
            }
        }
        None
    }

    #[cfg(feature = "sandbox")]
    fn object(&self, offset: usize, limit: usize) -> AnswerResult<serde_json::Value> {
        let start = self.input + offset;
        let bytes = self
            .memory
            .data(&self.store)
            .get(start..=start + limit)
            .ok_or(AnswerError::Computation)?;
        let end = bytes
            .iter()
            .position(|&b| b == 0)
            .ok_or(AnswerError::Computation)?;
        serde_json::from_slice::<serde_json::Value>(&bytes[..end])
            .ok()
            .filter(serde_json::Value::is_object)
            .ok_or(AnswerError::Computation)
    }
}

fn run(source: &str, input: &[u8]) -> AnswerResult<Guest> {
    if source.is_empty() || source.len() > MAX_PROGRAM_BYTES || source.contains('\0') {
        return Err(invalid("Use nonempty JavaScript up to 49152 UTF-8 bytes."));
    }
    if input.len() > INPUT_CAPACITY {
        return Err(AnswerError::Computation);
    }
    let mut guest = Guest::new().ok_or(AnswerError::Computation)?;
    let status = guest
        .execute(source, input)
        .ok_or(AnswerError::Computation)?;
    // Never echo an engine exception or a private source fragment.
    let hint = match status {
        0 => return Ok(guest),
        1 => return Err(AnswerError::Computation),
        3 => "Regular expressions are unavailable. Use string operations or arithmetic rounding.",
        4 => {
            "Do not redeclare state, event, resources or memory. Choose a separate local variable."
        }
        5 => "Supply one function body. Remove surrounding functions and top-level statements.",
        _ => {
            "Check quotes, brackets and expressions. Supply a function body with a return statement, without Markdown fences."
        }
    };
    let location = if status < 0 {
        let line = (status.unsigned_abs() as usize).min(source.lines().count().max(1));
        format!(" near line {line}")
    } else {
        String::new()
    };
    Err(AnswerError::Invalid(format!(
        "Invalid calculation{location}. {hint}"
    )))
}

#[cfg(feature = "host")]
pub(crate) fn check_syntax(source: &str) -> AnswerResult<()> {
    run(source, &[]).map(drop)
}

#[cfg(feature = "sandbox")]
pub(crate) fn calculate(
    source: &str,
    state: &serde_json::Value,
    event: &serde_json::Value,
    resources: &serde_json::Value,
    memory: &serde_json::Value,
) -> AnswerResult<(serde_json::Value, serde_json::Value)> {
    const OUTPUT_BYTES: usize = 128 * 1024;
    const MEMORY_BYTES: usize = 16 * 1024;
    let input = serde_json::to_vec(&[state, event, resources, memory])
        .map_err(|_| AnswerError::Computation)?;
    let guest = run(source, &input)?;
    Ok((
        guest.object(0, OUTPUT_BYTES)?,
        guest.object(OUTPUT_BYTES + 1, MEMORY_BYTES)?,
    ))
}
