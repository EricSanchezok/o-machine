// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Compiled only to WebAssembly. One fresh instance owns one compile or
// evaluation and its entire heap. There are no application imports.
#include "quickjs.c"

#define EXPORT(name) __attribute__((export_name(#name)))
#define BODY_START "(function(state,event,resources,memory){\n"
#define BODY_END "\n})"
#define INPUT_CAPACITY (1200 * 1024)
#define SOURCE_LIMIT (48 * 1024)
#define RESULT_LIMIT (128 * 1024)
#define MEMORY_LIMIT (16 * 1024)

// wasi-libc links these even without stdio or file access. Keep the module
// import-free. The host supplies fresh randomness only at initialization.
#include <wasi/api.h>

static uint8_t seed[64];
EXPORT(seed_ptr) uint8_t *seed_ptr(void) { return seed; }

int32_t __imported_wasi_snapshot_preview1_random_get(int32_t destination, int32_t count) {
    static size_t offset = 0;
    if ((size_t)count > sizeof(seed) - offset) return __WASI_ERRNO_INVAL;
    memcpy((void *)destination, seed + offset, count);
    offset += count;
    return __WASI_ERRNO_SUCCESS;
}

int32_t __imported_wasi_snapshot_preview1_fd_close(int32_t fd) { return __WASI_ERRNO_BADF; }

int32_t __imported_wasi_snapshot_preview1_fd_fdstat_get(int32_t fd, int32_t out) {
    return __WASI_ERRNO_BADF;
}

int32_t __imported_wasi_snapshot_preview1_fd_seek(int32_t fd, int64_t offset,
        int32_t whence, int32_t out) {
    return __WASI_ERRNO_BADF;
}

int32_t __imported_wasi_snapshot_preview1_fd_write(int32_t fd, int32_t vectors,
        int32_t count, int32_t out) {
    return __WASI_ERRNO_BADF;
}

static char source[sizeof(BODY_START) + SOURCE_LIMIT + sizeof(BODY_END)] = BODY_START;
static char inputs[INPUT_CAPACITY + 1];

EXPORT(source_ptr) char *source_ptr(void) { return source + sizeof(BODY_START) - 1; }
EXPORT(input_ptr) char *input_ptr(void) { return inputs; }

enum Result { OK, FAILED, SYNTAX, REGEXP, PARAMETER, BOUNDARY };

static int syntax_error(JSContext *ctx) {
    JSValue error = JS_GetException(ctx);
    const char *message = JS_ToCString(ctx, JS_GetPropertyStr(ctx, error, "message"));
    if (message && strstr(message, "RegExp are not supported")) return REGEXP;
    if (message && strstr(message, "redefinition of parameter")) return PARAMETER;
    const char *stack = JS_ToCString(ctx, JS_GetPropertyStr(ctx, error, "stack"));
    const char *location = stack ? strstr(stack, "answer:") : NULL;
    int line = location ? atoi(location + 7) : 0;
    return line > 1 && line <= SOURCE_LIMIT ? -(line - 1) : SYNTAX;
}

// The compiler stores the complete source span of the function literal.
// Accept exactly that literal, including its own last brace. No part of a
// supplied body can become a sibling expression or top-level statement.
static bool single_body(JSValue compiled, size_t length) {
    if (JS_VALUE_GET_TAG(compiled) != JS_TAG_FUNCTION_BYTECODE) return false;
    JSFunctionBytecode *script = JS_VALUE_GET_PTR(compiled);
    if (script->cpool_count != 1 ||
        JS_VALUE_GET_TAG(script->cpool[0]) != JS_TAG_FUNCTION_BYTECODE) return false;
    JSFunctionBytecode *body = JS_VALUE_GET_PTR(script->cpool[0]);
    return body->source && body->source_len == length - 2 &&
           !memcmp(body->source, source + 1, length - 2);
}

static bool write_value(JSContext *ctx, JSValue value, char *destination, size_t limit) {
    JSValue json = JS_JSONStringify(ctx, value, JS_UNDEFINED, JS_UNDEFINED);
    if (!JS_IsString(json)) return false;
    size_t size;
    const char *bytes = JS_ToCStringLen(ctx, &size, json);
    if (!bytes || size > limit) return false;
    memcpy(destination, bytes, size);
    destination[size] = 0;
    return true;
}

// A zero input length means syntax validation only. The client passes
// [state,event,resources,memory]. Inputs are reused for the two outputs.
EXPORT(process) int process(size_t source_len, size_t input_len) {
    if (!source_len || source_len > SOURCE_LIMIT || input_len > INPUT_CAPACITY) return FAILED;
    memcpy(source_ptr() + source_len, BODY_END, sizeof(BODY_END));
    size_t length = (sizeof(BODY_START) - 1) + source_len + (sizeof(BODY_END) - 1);
    JSRuntime *rt = JS_NewRuntime();
    if (!rt) return FAILED;
    JS_SetMemoryLimit(rt, 12 * 1024 * 1024);
    JS_SetMaxStackSize(rt, 256 * 1024);
    JSContext *ctx = JS_NewContextRaw(rt);
    if (!ctx || JS_AddIntrinsicBaseObjects(ctx) < 0 || JS_AddIntrinsicEval(ctx) < 0 ||
        JS_AddIntrinsicJSON(ctx) < 0 || JS_AddIntrinsicMapSet(ctx) < 0 ||
        JS_AddIntrinsicPromise(ctx) < 0) return FAILED;
    JSValue compiled = JS_Eval(ctx, source, length, "answer",
        JS_EVAL_TYPE_GLOBAL | JS_EVAL_FLAG_STRICT | JS_EVAL_FLAG_COMPILE_ONLY);
    if (JS_IsException(compiled)) return syntax_error(ctx);
    if (!single_body(compiled, length)) return BOUNDARY;
    if (!input_len) return OK;

    ctx->eval_internal = NULL;
    JSValue program = JS_EvalFunction(ctx, compiled);
    if (!JS_IsFunction(ctx, program)) return FAILED;
    JSValue values = JS_ParseJSON(ctx, inputs, input_len, "inputs");
    if (JS_IsException(values)) return FAILED;
    JSValue arguments[4];
    for (int i = 0; i < 4; i++) {
        arguments[i] = JS_GetPropertyUint32(ctx, values, i);
        if (JS_IsException(arguments[i])) return FAILED;
    }
    JSValue out = JS_Call(ctx, program, JS_UNDEFINED, 4, arguments);
    if (!JS_IsObject(out) || JS_IsPromise(out) ||
        !write_value(ctx, out, inputs, RESULT_LIMIT) ||
        !write_value(ctx, arguments[3], inputs + RESULT_LIMIT + 1, MEMORY_LIMIT) ||
        JS_IsJobPending(rt)) return FAILED;
    return OK;
}
