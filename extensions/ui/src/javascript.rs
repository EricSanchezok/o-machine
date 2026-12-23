// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A fresh, short-lived realm per interaction. The engine never receives a host
//! callback, module loader, native bridge, network client or filesystem handle.

use crate::contract::{AnswerError, AnswerResult, MAX_PROGRAM_BYTES, invalid};
use rquickjs::{Context, Ctx, Function, Runtime, context::intrinsic};
use std::time::{Duration, Instant};

fn isolated<T>(
    source: &str,
    run: impl for<'js> FnOnce(&Ctx<'js>, Function<'js>) -> AnswerResult<T>,
) -> AnswerResult<T> {
    if source.is_empty() || source.len() > MAX_PROGRAM_BYTES || source.contains('\0') {
        return Err(invalid("Use nonempty JavaScript up to 49152 UTF-8 bytes."));
    }
    let runtime = Runtime::new().map_err(|_| AnswerError::Computation)?;
    runtime.set_memory_limit(12 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    let deadline = Instant::now() + Duration::from_millis(75);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    // QuickJS needs the Promise machinery to safely create and release values
    // produced by async syntax. Disallow results and jobs, never pump the queue.
    let context = Context::custom::<(
        intrinsic::Eval,
        intrinsic::Json,
        intrinsic::MapSet,
        intrinsic::Promise,
    )>(&runtime)
    .map_err(|_| AnswerError::Computation)?;
    let result = context.with(|ctx| {
        // Passing the body as a Function constructor argument keeps its contents
        // inert during composition, even if they include delimiters or braces.
        let constructor: Function<'_> = ctx
            .globals()
            .get("Function")
            .map_err(|_| AnswerError::Computation)?;
        let function: Function<'_> = constructor
            .call((
                "state",
                "event",
                "resources",
                "memory",
                format!("\"use strict\";\n{source}"),
            ))
            .map_err(|_| {
                invalid(
                    "Check the JavaScript function body. Return an object of named display values.",
                )
            })?;
        run(&ctx, function)
    })?;
    // Never execute a queued job or accept a result that overran its budget
    // in a native operation between interpreter interrupts.
    if runtime.is_job_pending() || Instant::now() >= deadline {
        return Err(AnswerError::Computation);
    }
    Ok(result)
}

#[cfg(feature = "host")]
pub(crate) fn check_syntax(source: &str) -> AnswerResult<()> {
    isolated(source, |_, _| Ok(()))
}

#[cfg(feature = "sandbox")]
pub(crate) fn calculate(
    source: &str,
    state: &serde_json::Value,
    event: &serde_json::Value,
    resources: &serde_json::Value,
    memory: &serde_json::Value,
) -> AnswerResult<(serde_json::Value, serde_json::Value)> {
    isolated(source, |ctx, program| {
        let input = |value: &serde_json::Value| {
            ctx.json_parse(value.to_string())
                .map_err(|_| AnswerError::Computation)
        };
        let local = input(memory)?;
        let output: rquickjs::Value<'_> = program
            .call((
                input(state)?,
                input(event)?,
                input(resources)?,
                local.clone(),
            ))
            .map_err(|_| AnswerError::Computation)?;
        if !output.is_object() || output.is_promise() {
            return Err(AnswerError::Computation);
        }
        let decode = |value, limit| -> AnswerResult<serde_json::Value> {
            let json = ctx
                .json_stringify(value)
                .map_err(|_| AnswerError::Computation)?
                .ok_or(AnswerError::Computation)?
                .to_string()
                .map_err(|_| AnswerError::Computation)?;
            if json.len() > limit {
                return Err(AnswerError::Computation);
            }
            let result: serde_json::Value =
                serde_json::from_str(&json).map_err(|_| AnswerError::Computation)?;
            if !result.is_object() {
                return Err(AnswerError::Computation);
            }
            Ok(result)
        };
        Ok((decode(output, 128 * 1024)?, decode(local, 16 * 1024)?))
    })
}
