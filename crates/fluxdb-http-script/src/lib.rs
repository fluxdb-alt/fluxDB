//! Sandboxed JavaScript runner for HTTP pre-request / post-response scripts.
//!
//! Phase 0: QuickJS runtime, a Postman-style `pm` subset, bundled `crypto-js`,
//! console capture, and a hard timeout. No filesystem, network, process or env
//! access is exposed to the script.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rquickjs::{Context, Ctx, Function, Runtime};
use serde::{Deserialize, Serialize};

const CRYPTO_JS_SOURCE: &str = include_str!("../assets/crypto-js.min.js");
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);
/// 允许 `pm.sendRequest` 的脚本需要等待网络，放宽执行上限，但仍保持有界。
const HTTP_SCRIPT_TIMEOUT: Duration = Duration::from_secs(10);
/// 自定义导入脚本要解析完整文档，给稍长的执行时间；仍在后台线程运行。
const TRANSFORM_TIMEOUT: Duration = Duration::from_secs(5);
const MEMORY_LIMIT: usize = 64 * 1024 * 1024;
/// 导入转换需要把原始文档和 OpenAPI 结果同时留在沙箱内，放宽上限但仍保持有界。
const TRANSFORM_MEMORY_LIMIT: usize = 128 * 1024 * 1024;
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// 自定义导入的输入上限；`text` 与预解析的 `data` 会同时出现在输入 JSON 中。
pub const MAX_TRANSFORM_INPUT_BYTES: usize = 32 * 1024 * 1024;
/// 自定义导入脚本的输出上限。
pub const MAX_TRANSFORM_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// `pm.sendRequest` 的请求参数；由脚本归一化后交给宿主执行。
#[derive(Clone, Deserialize, Serialize)]
pub struct ScriptHttpRequest {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: String,
}

/// `pm.sendRequest` 的响应快照。
#[derive(Clone, Deserialize, Serialize)]
pub struct ScriptHttpResponse {
    pub code: u16,
    pub status: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub elapsed_ms: u64,
}

/// 宿主提供的同步 HTTP 执行器。引擎本身不引网络依赖，也不允许脚本访问
/// 文件、进程或环境变量；只有调用方显式传入时 `pm.sendRequest` 才可用。
pub type ScriptHttpExecutor =
    Arc<dyn Fn(ScriptHttpRequest) -> Result<ScriptHttpResponse, String> + Send + Sync>;

/// Response handed to post-response scripts.
#[derive(Clone, Serialize)]
pub struct ScriptResponse {
    pub code: u16,
    pub status: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub elapsed_ms: u64,
}

/// Request state handed to the script.
#[derive(Clone)]
pub struct ScriptInput {
    pub method: String,
    pub url: String,
    pub body: String,
    pub headers: Vec<(String, String)>,
    pub variables: BTreeMap<String, String>,
    /// Present for post-response scripts (`pm.response`).
    pub response: Option<ScriptResponse>,
}

impl Default for ScriptInput {
    fn default() -> Self {
        Self {
            method: "GET".to_string(),
            url: String::new(),
            body: String::new(),
            headers: Vec::new(),
            variables: BTreeMap::new(),
            response: None,
        }
    }
}

/// Request state after the script ran.
pub struct ScriptOutput {
    pub method: String,
    pub url: String,
    pub body: String,
    pub headers: Vec<(String, String)>,
    pub variables: BTreeMap<String, String>,
    /// `pm.environment` 的变更：值为 `Some` 表示设置，`None` 表示删除。
    pub environment_variables: BTreeMap<String, Option<String>>,
    pub logs: Vec<ScriptLog>,
}

#[derive(Deserialize)]
pub struct ScriptLog {
    pub level: String,
    pub message: String,
}

/// Script failure. Intentionally not `Debug`/`Serialize`: messages may embed
/// user data, and script-bearing values must not leak into logs or snapshots.
pub struct ScriptError {
    message: String,
}

impl ScriptError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Serialize)]
struct InputJson<'a> {
    method: &'a str,
    url: &'a str,
    body: &'a str,
    headers: &'a [(String, String)],
    variables: &'a BTreeMap<String, String>,
    response: Option<&'a ScriptResponse>,
}

#[derive(Deserialize)]
struct CollectedState {
    #[serde(default)]
    method: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(default)]
    variables: BTreeMap<String, String>,
    #[serde(default)]
    environment_variables: BTreeMap<String, Option<String>>,
    #[serde(default)]
    logs: Vec<ScriptLog>,
}

/// Run a script with the default timeout.
pub fn run_script(source: &str, input: &ScriptInput) -> Result<ScriptOutput, ScriptError> {
    run_script_with_libraries(source, input, &BTreeMap::new())
}

/// Run a script with project script-library modules resolvable by `require("name")`.
pub fn run_script_with_libraries(
    source: &str,
    input: &ScriptInput,
    libraries: &BTreeMap<String, String>,
) -> Result<ScriptOutput, ScriptError> {
    run_script_with_timeout(source, input, libraries, DEFAULT_TIMEOUT, None)
}

/// Run a script with an optional host HTTP executor backing `pm.sendRequest`.
pub fn run_script_with_libraries_and_http(
    source: &str,
    input: &ScriptInput,
    libraries: &BTreeMap<String, String>,
    http: Option<ScriptHttpExecutor>,
) -> Result<ScriptOutput, ScriptError> {
    run_script_with_timeout(source, input, libraries, HTTP_SCRIPT_TIMEOUT, http)
}

/// Run scripts in order; each one sees the request as rewritten by earlier scripts.
pub fn run_scripts_with_libraries(
    sources: &[String],
    input: &ScriptInput,
    libraries: &BTreeMap<String, String>,
) -> Result<ScriptOutput, ScriptError> {
    run_scripts_with_libraries_and_http(sources, input, libraries, None)
}

/// Like [`run_scripts_with_libraries`], with a host executor for `pm.sendRequest`.
pub fn run_scripts_with_libraries_and_http(
    sources: &[String],
    input: &ScriptInput,
    libraries: &BTreeMap<String, String>,
    http: Option<ScriptHttpExecutor>,
) -> Result<ScriptOutput, ScriptError> {
    let mut current = input.clone();
    let mut logs = Vec::new();
    let mut environment_variables = BTreeMap::new();
    for source in sources {
        let output = run_script_with_libraries_and_http(source, &current, libraries, http.clone())?;
        current.method = output.method;
        current.url = output.url;
        current.headers = output.headers;
        current.body = output.body;
        current.variables = output.variables;
        environment_variables.extend(output.environment_variables);
        logs.extend(output.logs);
    }
    Ok(ScriptOutput {
        method: current.method,
        url: current.url,
        body: current.body,
        headers: current.headers,
        variables: current.variables,
        environment_variables,
        logs,
    })
}

/// Run a generic transform script and return its JSON result.
///
/// The source runs as a function body with one argument `input`; it must
/// `return` a JSON-serializable object or a JSON string. The script has the
/// same sandbox restrictions as request scripts: no filesystem, network,
/// process or environment access.
pub fn run_transform(source: &str, input_json: &str) -> Result<String, ScriptError> {
    run_transform_with_timeout(source, input_json, TRANSFORM_TIMEOUT)
}

fn run_transform_with_timeout(
    source: &str,
    input_json: &str,
    timeout: Duration,
) -> Result<String, ScriptError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(ScriptError::new(format!(
            "script is too large ({} bytes, limit {MAX_SOURCE_BYTES})",
            source.len()
        )));
    }
    if input_json.len() > MAX_TRANSFORM_INPUT_BYTES {
        return Err(ScriptError::new(format!(
            "transform input is too large ({} bytes, limit {MAX_TRANSFORM_INPUT_BYTES})",
            input_json.len()
        )));
    }

    let (runtime, timed_out) = sandbox_runtime(timeout, TRANSFORM_MEMORY_LIMIT)?;
    let context = Context::full(&runtime).map_err(|error| ScriptError::new(error.to_string()))?;

    context.with(|ctx| {
        ctx.globals()
            .set("__fluxdb_transform_input", input_json)
            .map_err(|error| ScriptError::new(error.to_string()))?;
        ctx.globals()
            .set("__fluxdb_transform_source", source)
            .map_err(|error| ScriptError::new(error.to_string()))?;
        if let Err(error) = ctx.eval::<(), _>(TRANSFORM_PRELUDE) {
            return Err(eval_error(&ctx, error, &timed_out, timeout));
        }
        let output: String = ctx
            .eval("__fluxdb_transform_run()")
            .map_err(|error| eval_error(&ctx, error, &timed_out, timeout))?;
        if output.len() > MAX_TRANSFORM_OUTPUT_BYTES {
            return Err(ScriptError::new(format!(
                "transform output is too large ({} bytes, limit {MAX_TRANSFORM_OUTPUT_BYTES})",
                output.len()
            )));
        }
        Ok(output)
    })
}

fn run_script_with_timeout(
    source: &str,
    input: &ScriptInput,
    libraries: &BTreeMap<String, String>,
    timeout: Duration,
    http: Option<ScriptHttpExecutor>,
) -> Result<ScriptOutput, ScriptError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(ScriptError::new(format!(
            "script is too large ({} bytes, limit {MAX_SOURCE_BYTES})",
            source.len()
        )));
    }
    for (name, library_source) in libraries {
        if library_source.len() > MAX_SOURCE_BYTES {
            return Err(ScriptError::new(format!(
                "script library '{name}' is too large ({} bytes, limit {MAX_SOURCE_BYTES})",
                library_source.len()
            )));
        }
    }
    let libraries_json = if libraries.is_empty() {
        String::new()
    } else {
        serde_json::to_string(libraries).map_err(|error| ScriptError::new(error.to_string()))?
    };

    let input_json = serde_json::to_string(&InputJson {
        method: &input.method,
        url: &input.url,
        body: &input.body,
        headers: &input.headers,
        variables: &input.variables,
        response: input.response.as_ref(),
    })
    .map_err(|error| ScriptError::new(error.to_string()))?;

    let (runtime, timed_out) = sandbox_runtime(timeout, MEMORY_LIMIT)?;
    let context = Context::full(&runtime).map_err(|error| ScriptError::new(error.to_string()))?;

    context.with(|ctx| {
        ctx.globals()
            .set("__fluxdb_input", input_json)
            .map_err(|error| ScriptError::new(error.to_string()))?;
        ctx.globals()
            .set("__fluxdb_crypto_js_source", CRYPTO_JS_SOURCE)
            .map_err(|error| ScriptError::new(error.to_string()))?;
        if !libraries_json.is_empty() {
            ctx.globals()
                .set("__fluxdb_libraries_json", libraries_json)
                .map_err(|error| ScriptError::new(error.to_string()))?;
        }
        // 宿主 HTTP 执行器：引擎不直接依赖网络，只有调用方传入时脚本才能 sendRequest。
        if let Some(executor) = http.clone() {
            let send = Function::new(ctx.clone(), move |request_json: String| -> String {
                let outcome = serde_json::from_str::<ScriptHttpRequest>(&request_json)
                    .map_err(|error| error.to_string())
                    .and_then(|request| executor(request));
                match outcome {
                    Ok(response) => serde_json::to_string(&response).unwrap_or_else(|_| {
                        "{\"error\":\"response serialization failed\"}".to_string()
                    }),
                    Err(error) => serde_json::json!({ "error": error }).to_string(),
                }
            })
            .map_err(|error| ScriptError::new(error.to_string()))?;
            ctx.globals()
                .set("__fluxdb_http_send", send)
                .map_err(|error| ScriptError::new(error.to_string()))?;
        }

        if let Err(error) = ctx.eval::<(), _>(PRELUDE) {
            return Err(eval_error(&ctx, error, &timed_out, timeout));
        }
        // QuickJS compiles global scripts in strict mode, which rejects the
        // implicit globals Postman scripts commonly use (`pwd = ...`).
        // `new Function` bodies stay sloppy, matching Postman's sandbox.
        ctx.globals()
            .set("__fluxdb_user_source", source)
            .map_err(|error| ScriptError::new(error.to_string()))?;
        if let Err(error) = ctx.eval::<(), _>("new Function(__fluxdb_user_source)()") {
            return Err(eval_error(&ctx, error, &timed_out, timeout));
        }

        let collected: String = ctx
            .eval("__fluxdb_collect()")
            .map_err(|error| eval_error(&ctx, error, &timed_out, timeout))?;
        let state: CollectedState = serde_json::from_str(&collected)
            .map_err(|error| ScriptError::new(error.to_string()))?;

        Ok(ScriptOutput {
            method: if state.method.is_empty() {
                input.method.clone()
            } else {
                state.method
            },
            url: if state.url.is_empty() {
                input.url.clone()
            } else {
                state.url
            },
            body: state.body,
            headers: state.headers,
            variables: state.variables,
            environment_variables: state.environment_variables,
            logs: state.logs,
        })
    })
}

/// Create a bounded QuickJS runtime; the interrupt handler turns a timeout
/// into a normal script error instead of hanging the caller.
fn sandbox_runtime(
    timeout: Duration,
    memory_limit: usize,
) -> Result<(Runtime, Arc<AtomicBool>), ScriptError> {
    let runtime = Runtime::new().map_err(|error| ScriptError::new(error.to_string()))?;
    runtime.set_memory_limit(memory_limit);

    let timed_out = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + timeout;
    let timeout_flag = timed_out.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        if Instant::now() >= deadline {
            timeout_flag.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    })));
    Ok((runtime, timed_out))
}

fn eval_error(
    ctx: &Ctx<'_>,
    error: rquickjs::Error,
    timed_out: &AtomicBool,
    timeout: Duration,
) -> ScriptError {
    if timed_out.load(Ordering::SeqCst) {
        return ScriptError::new(format!("script timed out after {} ms", timeout.as_millis()));
    }
    let caught = ctx.catch();
    if caught.is_undefined() {
        return ScriptError::new(error.to_string());
    }
    let _ = ctx.globals().set("__fluxdb_last_error", caught);
    ctx.eval::<String, _>(
        "(function (error) {\
           if (!error) return 'script error';\
           if (typeof error === 'string') return error;\
           var head = (error.name || 'Error') + ': ' + (error.message || String(error));\
           return error.stack ? head + '\\n' + error.stack : head;\
         })(__fluxdb_last_error)",
    )
    .unwrap_or_else(|_| error.to_string())
    .into()
}

impl From<String> for ScriptError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

const TRANSFORM_PRELUDE: &str = r##"
(function () {
  "use strict";

  // 调试输出不落库；只保证用户脚本里的 console.log 不会中断转换。
  globalThis.console = {
    log: function () {},
    info: function () {},
    warn: function () {},
    error: function () {},
    debug: function () {}
  };

  globalThis.__fluxdb_transform_run = function () {
    var input = JSON.parse(globalThis.__fluxdb_transform_input);
    var result = (new Function("input", globalThis.__fluxdb_transform_source))(input);
    if (result === undefined || result === null) {
      throw new Error("script must return an OpenAPI object or JSON string");
    }
    var text = typeof result === "string" ? result : JSON.stringify(result);
    if (typeof text !== "string") {
      throw new Error("script must return a JSON-serializable object or string");
    }
    return text;
  };
})();
"##;

const PRELUDE: &str = r##"
(function () {
  "use strict";

  var input = JSON.parse(globalThis.__fluxdb_input);
  var state = {
    method: input.method,
    url: input.url,
    body: input.body,
    headers: input.headers.map(function (pair) { return [String(pair[0]), String(pair[1])]; }),
    variables: {},
    environment_variables: {},
    logs: []
  };
  Object.keys(input.variables || {}).forEach(function (name) {
    state.variables[name] = String(input.variables[name]);
  });

  function headerIndex(name) {
    var lower = String(name).toLowerCase();
    for (var i = 0; i < state.headers.length; i++) {
      if (state.headers[i][0].toLowerCase() === lower) return i;
    }
    return -1;
  }

  function asText(value) {
    return value === undefined || value === null ? "" : String(value);
  }

  // Postman/Apifox 同时接受 `set("Name", "value")` 与 `upsert({ key, value })`。
  function headerPair(name, value) {
    if (name !== null && typeof name === "object") {
      return [asText(name.key), asText(name.value)];
    }
    return [String(name), asText(value)];
  }

  var body = {
    mode: "raw",
    toJSON: function () {
      // Postman throws here; returning the raw text keeps debug logging of a
      // freshly encrypted (non-JSON) body from aborting the whole script.
      try { return JSON.parse(state.body); } catch (error) { return state.body; }
    },
    update: function (value) {
      if (value === undefined || value === null) state.body = "";
      else if (typeof value === "string") state.body = value;
      else state.body = JSON.stringify(value);
    },
    toString: function () { return state.body; }
  };
  Object.defineProperty(body, "raw", {
    enumerable: true,
    get: function () { return state.body; },
    set: function (value) { state.body = asText(value); }
  });

  var headers = {
    get: function (name) {
      var index = headerIndex(name);
      return index < 0 ? undefined : state.headers[index][1];
    },
    has: function (name) { return headerIndex(name) >= 0; },
    add: function (key, value) {
      state.headers.push(headerPair(key, value));
    },
    set: function (name, value) {
      var pair = headerPair(name, value);
      var index = headerIndex(pair[0]);
      if (index < 0) state.headers.push(pair);
      else state.headers[index] = [state.headers[index][0], pair[1]];
    },
    remove: function (name) {
      var lower = String(name).toLowerCase();
      state.headers = state.headers.filter(function (pair) {
        return pair[0].toLowerCase() !== lower;
      });
    },
    toObject: function () {
      var result = {};
      state.headers.forEach(function (pair) { result[pair[0]] = pair[1]; });
      return result;
    }
  };
  // Apifox 脚本常用 upsert，语义等同 set。
  headers.upsert = headers.set;

  // 查询串拆成 base / pairs / hash，参数方法改完再写回 state.url。
  function parseQuery() {
    var url = state.url;
    var hash = "";
    var hashIndex = url.indexOf("#");
    if (hashIndex >= 0) {
      hash = url.slice(hashIndex);
      url = url.slice(0, hashIndex);
    }
    var queryIndex = url.indexOf("?");
    var base = queryIndex >= 0 ? url.slice(0, queryIndex) : url;
    var query = queryIndex >= 0 ? url.slice(queryIndex + 1) : "";
    var pairs = [];
    if (query) {
      query.split("&").forEach(function (part) {
        if (!part) return;
        var eq = part.indexOf("=");
        var name = eq >= 0 ? part.slice(0, eq) : part;
        var value = eq >= 0 ? part.slice(eq + 1) : "";
        try { name = decodeURIComponent(name.replace(/\+/g, " ")); } catch (error) {}
        try { value = decodeURIComponent(value.replace(/\+/g, " ")); } catch (error) {}
        pairs.push([name, value]);
      });
    }
    return { base: base, pairs: pairs, hash: hash };
  }
  function writeQuery(parsed) {
    var query = parsed.pairs.map(function (pair) {
      return encodeURIComponent(pair[0]) + "=" + encodeURIComponent(pair[1]);
    }).join("&");
    state.url = parsed.base + (query ? "?" + query : "") + parsed.hash;
  }
  function paramIndex(pairs, name) {
    var lower = String(name).toLowerCase();
    for (var i = 0; i < pairs.length; i++) {
      if (String(pairs[i][0]).toLowerCase() === lower) return i;
    }
    return -1;
  }

  var params = {
    get: function (name) {
      var parsed = parseQuery();
      var index = paramIndex(parsed.pairs, name);
      return index < 0 ? undefined : parsed.pairs[index][1];
    },
    has: function (name) { return paramIndex(parseQuery().pairs, name) >= 0; },
    add: function (name, value) {
      var parsed = parseQuery();
      parsed.pairs.push([String(name), asText(value)]);
      writeQuery(parsed);
    },
    set: function (name, value) {
      var parsed = parseQuery();
      var lower = String(name).toLowerCase();
      parsed.pairs = parsed.pairs.filter(function (pair) {
        return String(pair[0]).toLowerCase() !== lower;
      });
      parsed.pairs.push([String(name), asText(value)]);
      writeQuery(parsed);
    },
    upsert: function (name, value) {
      if (params.has(name)) params.set(name, value);
      else params.add(name, value);
    },
    remove: function (name) {
      var parsed = parseQuery();
      var lower = String(name).toLowerCase();
      parsed.pairs = parsed.pairs.filter(function (pair) {
        return String(pair[0]).toLowerCase() !== lower;
      });
      writeQuery(parsed);
    },
    toObject: function () {
      var result = {};
      parseQuery().pairs.forEach(function (pair) { result[pair[0]] = pair[1]; });
      return result;
    }
  };

  function variableScope(set, unset) {
    return {
      get: function (name) {
        return Object.prototype.hasOwnProperty.call(state.variables, name)
          ? state.variables[name]
          : undefined;
      },
      set: set,
      unset: unset,
      has: function (name) {
        return Object.prototype.hasOwnProperty.call(state.variables, name);
      },
      toObject: function () {
        var result = {};
        Object.keys(state.variables).forEach(function (name) {
          result[name] = state.variables[name];
        });
        return result;
      }
    };
  }
  var variables = variableScope(
    function (name, value) { state.variables[String(name)] = asText(value); },
    function (name) { delete state.variables[String(name)]; }
  );
  var environment = variableScope(
    function (name, value) {
      var key = String(name);
      var text = asText(value);
      state.variables[key] = text;
      state.environment_variables[key] = text;
    },
    function (name) {
      var key = String(name);
      delete state.variables[key];
      state.environment_variables[key] = null;
    }
  );

  var request = { headers: headers, body: body, params: params };
  Object.defineProperty(request, "method", {
    enumerable: true,
    get: function () { return state.method; },
    set: function (value) { state.method = asText(value); }
  });
  Object.defineProperty(request, "url", {
    enumerable: true,
    get: function () { return state.url; },
    set: function (value) { state.url = asText(value); }
  });

  globalThis.pm = {
    variables: variables,
    environment: environment,
    request: request
  };

  function replaceVariables(text) {
    return String(text).replace(/\{\{\s*([^{}]+?)\s*\}\}/g, function (match, name) {
      return Object.prototype.hasOwnProperty.call(state.variables, name)
        ? state.variables[name]
        : match;
    });
  }
  function normalizeHeaders(header) {
    var result = [];
    if (!header) return result;
    if (Array.isArray(header)) {
      header.forEach(function (item) {
        if (typeof item === "string") {
          var index = item.indexOf(":");
          if (index >= 0) {
            result.push([item.slice(0, index).trim(), item.slice(index + 1).trim()]);
          }
        } else if (Array.isArray(item)) {
          result.push([String(item[0]), asText(item[1])]);
        } else if (item && item.key !== undefined) {
          result.push([String(item.key), asText(item.value)]);
        }
      });
      return result;
    }
    if (typeof header === "object") {
      Object.keys(header).forEach(function (name) {
        result.push([name, asText(header[name])]);
      });
    }
    return result;
  }
  function normalizeBody(bodyValue) {
    if (bodyValue === undefined || bodyValue === null) return "";
    if (typeof bodyValue === "string") return bodyValue;
    if (typeof bodyValue.raw === "string") return bodyValue.raw;
    var pairs = bodyValue.urlencoded || bodyValue.formdata;
    if (Array.isArray(pairs)) {
      return pairs.map(function (pair) {
        return encodeURIComponent(pair.key) + "=" + encodeURIComponent(pair.value);
      }).join("&");
    }
    return stringify(bodyValue);
  }
  function httpResponse(result) {
    var responseHeaders = (result.headers || []).map(function (pair) {
      return [String(pair[0]), String(pair[1])];
    });
    return {
      code: result.code,
      status: result.status,
      responseTime: result.elapsed_ms,
      headers: {
        get: function (name) {
          var lower = String(name).toLowerCase();
          for (var i = 0; i < responseHeaders.length; i++) {
            if (responseHeaders[i][0].toLowerCase() === lower) return responseHeaders[i][1];
          }
          return undefined;
        },
        has: function (name) { return this.get(name) !== undefined; },
        toObject: function () {
          var headers = {};
          responseHeaders.forEach(function (pair) { headers[pair[0]] = pair[1]; });
          return headers;
        }
      },
      text: function () { return result.body; },
      json: function () {
        try { return JSON.parse(result.body); } catch (error) { return result.body; }
      }
    };
  }
  globalThis.pm.sendRequest = function (requestValue, callback) {
    if (typeof globalThis.__fluxdb_http_send !== "function") {
      throw new Error("pm.sendRequest is not available in this context");
    }
    var normalized = typeof requestValue === "string" ? { url: requestValue } : (requestValue || {});
    var payload = {
      method: asText(normalized.method || "GET"),
      url: replaceVariables(asText(normalized.url || normalized.uri || "")),
      headers: normalizeHeaders(normalized.header || normalized.headers).map(function (pair) {
        return [pair[0], replaceVariables(pair[1])];
      }),
      body: replaceVariables(normalizeBody(normalized.body))
    };
    var raw = globalThis.__fluxdb_http_send(JSON.stringify(payload));
    var result = JSON.parse(raw);
    var error = null;
    var response = null;
    if (result && result.error !== undefined) error = String(result.error);
    else response = httpResponse(result);
    if (typeof callback === "function") callback(error, response);
    return response;
  };

  if (input.response) {
    var responseHeaders = input.response.headers.map(function (pair) {
      return [String(pair[0]), String(pair[1])];
    });
    var responseBody = input.response.body;
    globalThis.pm.response = {
      code: input.response.code,
      status: input.response.status,
      responseTime: input.response.elapsed_ms,
      headers: {
        get: function (name) {
          var lower = String(name).toLowerCase();
          for (var i = 0; i < responseHeaders.length; i++) {
            if (responseHeaders[i][0].toLowerCase() === lower) return responseHeaders[i][1];
          }
          return undefined;
        },
        has: function (name) { return this.get(name) !== undefined; },
        toObject: function () {
          var result = {};
          responseHeaders.forEach(function (pair) { result[pair[0]] = pair[1]; });
          return result;
        }
      },
      text: function () { return responseBody; },
      json: function () {
        try { return JSON.parse(responseBody); } catch (error) { return responseBody; }
      }
    };
  }

  function stringify(value) {
    if (typeof value === "string") return value;
    try {
      var text = JSON.stringify(value);
      return text === undefined ? String(value) : text;
    } catch (error) {
      return String(value);
    }
  }
  function logger(level) {
    return function () {
      var parts = [];
      for (var i = 0; i < arguments.length; i++) parts.push(stringify(arguments[i]));
      state.logs.push({ level: level, message: parts.join(" ") });
    };
  }
  globalThis.console = {
    log: logger("log"),
    info: logger("info"),
    warn: logger("warn"),
    error: logger("error"),
    debug: logger("debug")
  };

  var moduleSources = Object.create(null);
  var moduleCache = Object.create(null);
  globalThis.__fluxdb_define_module = function (name, source) {
    moduleSources[name] = source;
  };
  globalThis.require = function (name) {
    if (moduleCache[name]) return moduleCache[name].exports;
    var source = moduleSources[name];
    if (typeof source !== "string") throw new Error("Cannot find module '" + name + "'");
    var module = { exports: {} };
    moduleCache[name] = module;
    try {
      new Function("module", "exports", source)(module, module.exports);
    } catch (error) {
      delete moduleCache[name];
      throw error;
    }
    return module.exports;
  };

  globalThis.__fluxdb_define_module("crypto-js", globalThis.__fluxdb_crypto_js_source);
  delete globalThis.__fluxdb_crypto_js_source;

  if (typeof globalThis.__fluxdb_libraries_json === "string") {
    var libraries = JSON.parse(globalThis.__fluxdb_libraries_json);
    for (var libraryName in libraries) {
      if (libraryName === "crypto-js") continue;
      globalThis.__fluxdb_define_module(libraryName, libraries[libraryName]);
    }
    delete globalThis.__fluxdb_libraries_json;
  }

  globalThis.__fluxdb_collect = function () {
    return JSON.stringify({
      method: state.method,
      url: state.url,
      body: state.body,
      headers: state.headers,
      variables: state.variables,
      environment_variables: state.environment_variables,
      logs: state.logs
    });
  };
})();
"##;

#[cfg(test)]
mod tests {
    use super::*;

    const USER_AES_SCRIPT: &str = r#"
var cryptoJs = require("crypto-js");

var reqBody = pm.request.body
const csrfToken = pm.variables.get("csrfToken");
console.log("csrfToken111", csrfToken);

const md5Hash = cryptoJs.MD5(csrfToken).toString();
const key = cryptoJs.enc.Utf8.parse(md5Hash);
const iv = cryptoJs.enc.Utf8.parse(md5Hash);
const plaintext = reqBody.raw;
pwd = cryptoJs.enc.Utf8.parse(plaintext)
const encrypted = cryptoJs.AES.encrypt(pwd, key, {
  mode: cryptoJs.mode.CBC,
  padding: cryptoJs.pad.Pkcs7,
  iv
})
console.log(encrypted.toString());

var body = pm.request.body.toJSON();
console.log("body 对象", body);

pm.request.body.update(encrypted.toString());
console.log("修改后 body", pm.request.body.toJSON());
"#;

    fn run_ok(source: &str, input: &ScriptInput) -> ScriptOutput {
        match run_script(source, input) {
            Ok(output) => output,
            Err(error) => panic!("script failed: {}", error.message()),
        }
    }

    fn input_with_csrf(body: &str) -> ScriptInput {
        let mut input = ScriptInput {
            method: "POST".to_string(),
            url: "https://example.test/api".to_string(),
            body: body.to_string(),
            ..Default::default()
        };
        input
            .variables
            .insert("csrfToken".to_string(), "abc123".to_string());
        input
    }

    #[test]
    fn runs_user_aes_script_with_bundled_crypto_js() {
        let plaintext = r#"{"name":"fluxdb","n":1}"#;
        let output = run_ok(USER_AES_SCRIPT, &input_with_csrf(plaintext));

        assert_ne!(output.body, plaintext);
        // Cross-checked against crypto-js 4.2.0 under Node.
        assert_eq!(output.body, "PQb7TYX0PNvvcNOpPzhQRcvoiLx6nOXxIXwng8sNViY=");
        assert!(
            output
                .body
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '='),
            "ciphertext should be base64: {}",
            output.body
        );
        assert!(
            output
                .logs
                .iter()
                .any(|log| log.message == "csrfToken111 abc123")
        );
        assert!(output.variables.contains_key("csrfToken"));
    }

    #[test]
    fn mutations_are_returned() {
        let source = r#"
pm.request.headers.set("X-Test", "1");
pm.request.headers.add("X-Multi", "a");
pm.variables.set("token", "t-1");
console.log("done");
"#;
        let output = run_ok(source, &ScriptInput::default());

        assert!(
            output
                .headers
                .iter()
                .any(|(k, v)| k == "X-Test" && v == "1")
        );
        assert!(
            output
                .headers
                .iter()
                .any(|(k, v)| k == "X-Multi" && v == "a")
        );
        assert_eq!(
            output.variables.get("token").map(String::as_str),
            Some("t-1")
        );
        assert_eq!(output.logs.len(), 1);
        assert_eq!(output.logs[0].level, "log");
    }

    #[test]
    fn environment_mutations_are_tracked_separately() {
        let output = run_ok(
            r#"
pm.environment.set("token", "t-1");
pm.environment.unset("old");
pm.variables.set("local", "l-1");
"#,
            &ScriptInput::default(),
        );

        assert_eq!(
            output.environment_variables.get("token"),
            Some(&Some("t-1".to_string()))
        );
        assert_eq!(output.environment_variables.get("old"), Some(&None));
        assert!(!output.environment_variables.contains_key("local"));
        assert_eq!(
            output.variables.get("local").map(String::as_str),
            Some("l-1")
        );
    }

    #[test]
    fn script_rewrites_method_url_and_query_params() {
        let input = ScriptInput {
            method: "GET".to_string(),
            url: "https://example.test/api?keep=1&drop=2".to_string(),
            ..Default::default()
        };
        let output = run_ok(
            r#"
pm.request.method = "post";
pm.request.url = pm.request.url.replace("https://", "http://");
pm.request.params.set("keep", "changed");
pm.request.params.add("added", "a b");
pm.request.params.remove("drop");
pm.request.headers.upsert("X-Token", "t-1");
pm.environment.set("env", "dev");
console.log(pm.request.params.get("keep"), pm.request.url);
"#,
            &input,
        );
        assert_eq!(output.method, "post");
        assert_eq!(
            output.url,
            "http://example.test/api?keep=changed&added=a%20b"
        );
        assert!(
            output
                .headers
                .iter()
                .any(|(name, value)| name == "X-Token" && value == "t-1")
        );
        assert_eq!(output.variables.get("env").map(String::as_str), Some("dev"));
        assert_eq!(
            output.logs[0].message,
            "changed http://example.test/api?keep=changed&added=a%20b"
        );
    }

    #[test]
    fn send_request_uses_host_executor_and_resolved_variables() {
        use std::sync::{Arc, Mutex};

        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = seen.clone();
        let executor: ScriptHttpExecutor = Arc::new(move |request| {
            captured.lock().expect("capture lock").push(request.clone());
            Ok(ScriptHttpResponse {
                code: 200,
                status: "OK".to_string(),
                headers: vec![("Content-Type".to_string(), "application/json".to_string())],
                body: r#"{"result":"csrf-ok"}"#.to_string(),
                elapsed_ms: 7,
            })
        });
        let mut input = ScriptInput {
            url: "https://example.test/api".to_string(),
            ..Default::default()
        };
        input
            .variables
            .insert("api".to_string(), "https://auth.test".to_string());
        input
            .variables
            .insert("appId".to_string(), "app-1".to_string());
        let output = run_script_with_libraries_and_http(
            r#"
pm.sendRequest({
  method: "POST",
  url: "{{api}}/csrf",
  header: [{ key: "X-Auth-AppId", value: "{{appId}}" }],
  body: { mode: "raw", raw: '{"user":"alice"}' }
}, function (err, res) {
  if (err) { throw new Error(err); }
  pm.request.headers.set("X-CSRF", res.json().result);
  pm.request.body.update(res.text());
});
"#,
            &input,
            &BTreeMap::new(),
            Some(executor),
        )
        .ok()
        .expect("script with pm.sendRequest must run");

        let requests = seen.lock().expect("capture lock");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].url, "https://auth.test/csrf");
        assert_eq!(
            requests[0].headers,
            vec![("X-Auth-AppId".to_string(), "app-1".to_string())]
        );
        assert_eq!(requests[0].body, r#"{"user":"alice"}"#);
        drop(requests);
        assert!(
            output
                .headers
                .iter()
                .any(|(name, value)| name == "X-CSRF" && value == "csrf-ok")
        );
        assert_eq!(output.body, r#"{"result":"csrf-ok"}"#);
    }

    #[test]
    fn headers_upsert_accepts_key_value_object() {
        let input = ScriptInput {
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            ..Default::default()
        };
        let output = run_ok(
            r#"
pm.request.headers.upsert({ key: "X-Auth-CSRF", value: "csrf-token" });
pm.request.headers.add({ key: "X-Extra", value: 1 });
"#,
            &input,
        );
        assert!(
            output
                .headers
                .iter()
                .any(|(name, value)| name == "X-Auth-CSRF" && value == "csrf-token"),
            "upsert 的对象写法必须写入真实请求头"
        );
        assert!(
            output
                .headers
                .iter()
                .any(|(name, value)| name == "X-Extra" && value == "1"),
            "add 的对象写法同样生效"
        );
        assert!(
            !output
                .headers
                .iter()
                .any(|(name, _)| name == "[object Object]"),
            "对象参数不能被当成请求头名"
        );
    }

    #[test]
    fn post_script_reads_response_and_sets_variables() {
        let mut input = ScriptInput::default();
        input.response = Some(ScriptResponse {
            code: 201,
            status: "Created".to_string(),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: r#"{"data":{"token":"abc"}}"#.to_string(),
            elapsed_ms: 12,
        });
        let output = run_ok(
            r#"
const data = pm.response.json();
pm.variables.set("token", data.data.token);
console.log(pm.response.code, pm.response.status, pm.response.responseTime);
console.log(pm.response.headers.get("content-type"));
"#,
            &input,
        );
        assert_eq!(
            output.variables.get("token").map(String::as_str),
            Some("abc")
        );
        assert_eq!(output.logs[0].message, "201 Created 12");
        assert_eq!(output.logs[1].message, "application/json");
    }

    #[test]
    fn sandbox_exposes_no_host_apis() {
        let output = run_ok(
            "console.log(typeof fetch, typeof process, typeof XMLHttpRequest);",
            &ScriptInput::default(),
        );
        assert_eq!(output.logs[0].message, "undefined undefined undefined");
    }

    #[test]
    fn infinite_loop_is_interrupted() {
        let error = run_script_with_timeout(
            "while (true) {}",
            &ScriptInput::default(),
            &BTreeMap::new(),
            Duration::from_millis(50),
            None,
        )
        .err()
        .expect("timeout must fail");
        assert!(error.message().contains("timed out"), "{}", error.message());
    }

    #[test]
    fn unknown_module_is_rejected() {
        let error = run_script("require('fs')", &ScriptInput::default())
            .err()
            .expect("require must fail");
        assert!(
            error.message().contains("Cannot find module 'fs'"),
            "{}",
            error.message()
        );
    }

    #[test]
    fn library_module_resolves_by_name() {
        let mut libraries = BTreeMap::new();
        libraries.insert(
            "sign".to_string(),
            "var cryptoJs = require('crypto-js');\n\
             module.exports.sign = function (value) { return cryptoJs.MD5(value).toString(); };"
                .to_string(),
        );
        let output = run_script_with_libraries(
            "pm.request.body.update(require('sign').sign('abc'));",
            &ScriptInput::default(),
            &libraries,
        )
        .ok()
        .expect("script with library must run");
        assert_eq!(output.body, "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn scripts_run_in_order_and_see_prior_changes() {
        let sources = vec![
            "pm.variables.set('tag', 'first');\npm.request.body.update('a');".to_string(),
            "pm.request.body.update(pm.request.body.raw + '-' + pm.variables.get('tag'));"
                .to_string(),
        ];
        let output =
            run_scripts_with_libraries(&sources, &ScriptInput::default(), &BTreeMap::new())
                .ok()
                .expect("chained scripts must run");
        assert_eq!(output.body, "a-first");
        assert_eq!(
            output.variables.get("tag").map(String::as_str),
            Some("first")
        );
    }

    #[test]
    fn syntax_error_reports_message() {
        let error = run_script("var = ;", &ScriptInput::default())
            .err()
            .expect("syntax error must fail");
        assert!(!error.message().is_empty());
    }

    #[test]
    fn transform_returns_json_from_object() {
        let input = r#"{"text":"raw","fileName":"demo.json","data":{"name":"pets"}}"#;
        let output = run_transform(
            "return { openapi: '3.0.3', paths: {}, info: { title: input.data.name } };",
            input,
        )
        .ok()
        .expect("transform must run");
        let value: serde_json::Value = serde_json::from_str(&output).expect("json output");
        assert_eq!(value["openapi"], "3.0.3");
        assert_eq!(value["info"]["title"], "pets");
    }

    #[test]
    fn transform_accepts_json_string_and_has_no_host_apis() {
        let output = run_transform(
            "console.log('debug'); return JSON.stringify({ openapi: '3.1.0', paths: {}, probe: typeof fetch + typeof process });",
            "{}",
        )
        .ok()
        .expect("transform must run");
        let value: serde_json::Value = serde_json::from_str(&output).expect("json output");
        assert_eq!(value["openapi"], "3.1.0");
        assert_eq!(value["probe"], "undefinedundefined");
    }

    #[test]
    fn transform_requires_a_return_value() {
        let error = run_transform("", "{}").expect_err("missing return must fail");
        assert!(
            error.message().contains("must return"),
            "{}",
            error.message()
        );
    }

    #[test]
    fn transform_infinite_loop_is_interrupted() {
        let error = run_transform_with_timeout("while (true) {}", "{}", Duration::from_millis(50))
            .expect_err("timeout must fail");
        assert!(error.message().contains("timed out"), "{}", error.message());
    }
}
