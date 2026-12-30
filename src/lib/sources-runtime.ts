/**
 * 自定义音源运行时（前端侧）：隐藏沙箱 iframe + 洛雪 `globalThis.lx` 兼容桥。
 *
 * ## 沙箱
 * iframe 用 `sandbox="allow-scripts"`（无 allow-same-origin）：
 * - 脚本看不到主窗口 DOM / localStorage / window 父对象；
 * - 只能通过 `postMessage` 跟父页面说话（事件名带随机前缀 token 防伪造）；
 * - 沙箱是 opaque origin：不能直接 fetch 跨源读取响应，但网络出口本身未被浏览器硬禁；
 *   因此安全边界放在 `sources_http` 的 SSRF 拦截 + `media` 协议的 Origin/目录白名单。
 *
 * ## 与洛雪 preload.js 的对照
 * | 洛雪 | 这里 |
 * |---|---|
 * | contextBridge 注入 lx | iframe 里先用内联脚本定义 `lx` 桥，再执行用户脚本 |
 * | lx.request (needle) | 父页面调 `api.sourcesHttp`（Rust reqwest） |
 * | lx.utils.crypto/buffer/zlib | 父页面调 `api.sourcesCrypto`（Rust ring/aes/flate2） |
 * | inited / request / updateAlert | postMessage 同名事件（request 带 requestKey） |
 *
 * ## 生命周期
 * - `setActive(id)` 启动/切换（单实例：先销毁旧 iframe 再建新的）
 * - `sendRequest(req, timeoutMs)` 取链，走 `requestKey` 关联响应
 * - 宿主超时 20s（与洛雪一致）
 */
import { listen } from "@tauri-apps/api/event";
import { api } from "@/lib/api";

export interface ScriptRequest {
  source: string;
  action: "musicUrl" | "lyric" | "pic";
  info: { type?: string | null; musicInfo: Record<string, unknown> };
}

export interface ScriptResult {
  source: string;
  action: string;
  /** musicUrl/pic: URL 字符串；lyric: {lyric,tlyric,rlyric,lxlyric} */
  data: unknown;
}

export interface RuntimeStatus {
  state: "idle" | "loading" | "ready" | "error";
  name?: string;
  message?: string;
  sources?: Record<string, { name?: string; actions: string[]; qualitys: string[] }>;
}


let iframe: HTMLIFrameElement | null = null;
let scriptName = "";
let token = "";
const pendingByKey = new Map<string, { resolve: (v: unknown) => void; reject: (e: Error) => void; timer: number }>();
const statusListeners = new Set<(s: RuntimeStatus) => void>();
let status: RuntimeStatus = { state: "idle" };
let messageListener: ((ev: MessageEvent) => void) | null = null;
let readyResolvers: { resolve: (s: Record<string, unknown>) => void; reject: (e: Error) => void } | null = null;
let readyTimer = 0;
let pingTimer = 0;
let runGen = 0;

function setStatus(s: RuntimeStatus) {
  status = s;
  for (const fn of statusListeners) fn(s);
}

export function onStatus(fn: (s: RuntimeStatus) => void): () => void {
  statusListeners.add(fn);
  fn(status);
  return () => statusListeners.delete(fn);
}

export function currentStatus(): RuntimeStatus {
  return status;
}

function rand(): string {
  return Math.random().toString(36).slice(2) + Math.random().toString(36).slice(2);
}

/** 给脚本用的 lx 桥（在 iframe 内执行）。只用 ES5 级别的语法，避免沙箱内转译问题。 */
function buildBridge(token: string): string {
  return "(" + BRIDGE_FN + ")(" + JSON.stringify(token) + ");";
}

/** 沙箱内要执行的 lx 桥（纯字符串，避免 TS 下 toString 丢失类型注解导致 SyntaxError）。 */
const BRIDGE_FN = `function (tk) {

  // @ts-ignore 沙箱全局
  var g = globalThis;
  var send = function (type, payload) {
    // 沙箱（opaque origin）里 parent.postMessage 在个别 WebView2 版本可能拿不到
    // parent 引用；window.top / document.defaultView 作为兜底。
    var msg = { __lx: tk, type: type, payload: payload };
    // 与探针一致：直接 parent.postMessage（sandbox 里 window.parent 这个 getter 可能抛错，
    // 之前 catch 里退回 window → 消息发给了自己，父页面收不到 → pong=false）
    try { parent.postMessage(msg, "*"); return; } catch (e) {}
    try { window.top.postMessage(msg, "*"); return; } catch (e) {}
    try { window.postMessage(msg, "*"); } catch (e) {}
  };
  var EVENT_NAMES = { request: "request", inited: "inited", updateAlert: "updateAlert" };
  var handlers= {};
  var isInited = false;
  var isUpdateAlertShown = false;
  var callbacks= {};
  var cbSeq = 0;

  var lx= {
    version: "2.0.0",
    env: "desktop",
    EVENT_NAMES: EVENT_NAMES,
    on: function (name, handler) {
      if (name !== "request") return Promise.reject(new Error("The event is not supported: " + name));
      handlers.request = handler;
      return Promise.resolve();
    },
    send: function (name, data) {
      return new Promise(function (resolve, reject) {
        if (name === "inited") {
          if (isInited) return reject(new Error("Script is inited"));
          isInited = true;
          send("inited", data);
          return resolve();
        }
        if (name === "updateAlert") {
          if (isUpdateAlertShown) return reject(new Error("The update alert can only be called once."));
          isUpdateAlertShown = true;
          send("updateAlert", data);
          return resolve();
        }
        reject(new Error("The event is not supported: " + name));
      });
    },
    request: function (url, opts, cb) {
      var id = "http_" + cbSeq++;
      callbacks[id] = cb;
      var realOpts = opts || {};
      if (realOpts && realOpts.body && typeof realOpts.body !== "string") {
        var copy = {};
        for (var k in realOpts) if (Object.prototype.hasOwnProperty.call(realOpts, k)) copy[k] = realOpts[k];
        try { copy.body = { __lxB64: bytesToB64(bytesOf(realOpts.body)) }; } catch (e) {}
        realOpts = copy;
      }
      send("http", { id: id, url: String(url), opts: realOpts });
      return function () {
        delete callbacks[id];
      };
    },
    utils: {},
  };

  // 工具函数：异步请求父页面/Rust 实现
  function utilCall(op, args) {
    var id = "u_" + cbSeq++;
    return new Promise(function (resolve, reject) {
      callbacks[id] = { resolve: resolve, reject: reject };
      send("util", { id: id, op: op, args: args });
    });
  }
  var ret = function (v) {
    return Promise.resolve(v);
  };
  function b64ToBytes(b64) {
    var bin = atob(String(b64 || ""));
    var u = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i) & 255;
    return u;
  }
  function bytesToB64(u8) {
    var bin = "";
    for (var i = 0; i < u8.length; i += 32768) {
      var chunk = [];
      for (var j = i; j < i + 32768 && j < u8.length; j++) chunk.push(u8[j]);
      bin += String.fromCharCode.apply(null, chunk);
    }
    return btoa(bin);
  }
  function utf8ToBytes(str) {
    try { return new TextEncoder().encode(String(str)); }
    catch (e) {
      var s = unescape(encodeURIComponent(String(str)));
      var u = new Uint8Array(s.length);
      for (var i = 0; i < s.length; i++) u[i] = s.charCodeAt(i) & 255;
      return u;
    }
  }
  function hexToBytes(h) {
    var clean = String(h || "").replace(/[^0-9a-fA-F]/g, "");
    if (clean.length % 2) clean = "0" + clean;
    var u = new Uint8Array(clean.length / 2);
    for (var i = 0; i < u.length; i++) u[i] = parseInt(clean.substr(i * 2, 2), 16) & 255;
    return u;
  }
  function bytesToStr(u8, enc) {
    var e = String(enc || "utf8").toLowerCase();
    if (e === "hex") {
      var out = "";
      for (var i = 0; i < u8.length; i++) out += (u8[i] & 255).toString(16).padStart(2, "0");
      return out;
    }
    if (e === "base64") return bytesToB64(u8);
    if (e === "binary" || e === "latin1") {
      var bin = "";
      for (var j = 0; j < u8.length; j++) bin += String.fromCharCode(u8[j] & 255);
      return bin;
    }
    try { return new TextDecoder("utf-8").decode(u8); }
    catch (err) {
      try { return decodeURIComponent(escape(bytesToStr(u8, "latin1"))); } catch (e2) { return bytesToStr(u8, "latin1"); }
    }
  }
  function bytesOf(v, inputEnc) {
    if (v == null) return new Uint8Array(0);
    if (v && v.__buf) {
      if (v.bytes) return new Uint8Array(v.bytes);
      return bytesOf(v.data, v.enc);
    }
    if (v instanceof ArrayBuffer) return new Uint8Array(v);
    if (typeof ArrayBuffer.isView === "function" && ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
    if (Array.isArray(v) || (typeof v !== "string" && typeof v.length === "number")) {
      var arr = Array.prototype.slice.call(v);
      var out = new Uint8Array(arr.length);
      for (var j = 0; j < arr.length; j++) out[j] = Number(arr[j]) & 255;
      return out;
    }
    return utf8ToBytes(String(v));
  }
  function makeBuf(u8) {
    return {
      __buf: true,
      bytes: u8,
      data: Array.prototype.slice.call(u8),
      length: u8.length,
      toString: function (enc) { return bytesToStr(u8, enc || "utf8"); },
      slice: function (a, b) { return makeBuf(u8.slice(a, b)); },
      subarray: function (a, b) { return makeBuf(u8.subarray(a, b)); },
      writeUInt32BE: function (val, off) {
        var o = off || 0;
        u8[o] = (val >>> 24) & 255; u8[o + 1] = (val >>> 16) & 255;
        u8[o + 2] = (val >>> 8) & 255; u8[o + 3] = val & 255;
        this.data = Array.prototype.slice.call(u8);
      },
      readUInt32BE: function (off) {
        var o = off || 0;
        return ((u8[o] << 24) >>> 0) + (u8[o + 1] << 16) + (u8[o + 2] << 8) + u8[o + 3];
      },
    };
  }
  function bufFrom(d, enc) { return makeBuf(bytesOf(d, enc)); }
  function cryptoArg(v) {
    if (v && (v.__buf || (typeof v !== "string" && (Array.isArray(v) || (typeof ArrayBuffer !== "undefined" && (v instanceof ArrayBuffer || (ArrayBuffer.isView && ArrayBuffer.isView(v)))))))) {
      return { __lxB64: bytesToB64(bytesOf(v)) };
    }
    return v == null ? "" : String(v);
  }
  function toStr(v, enc) {
    if (v && v.__buf) return bytesToStr(bytesOf(v), enc || "utf8");
    if (v && v.__lxB64) return bytesToStr(b64ToBytes(v.__lxB64), enc || "utf8");
    if (v instanceof Uint8Array || Array.isArray(v)) return bytesToStr(bytesOf(v), enc || "utf8");
    if (typeof v === "string" && !enc) return v;
    if (typeof v === "string" && (enc === "hex" || enc === "base64")) return bytesToStr(utf8ToBytes(v), enc);
    return v == null ? "" : String(v);
  }

  lx.utils.crypto = {
    md5: function (str) { return utilCall("md5", [cryptoArg(str)]); },
    aesEncrypt: function (buf, mode, key, iv) {
      return utilCall("aesEncrypt", [cryptoArg(buf), mode || "aes-128-cbc", cryptoArg(key), iv ? cryptoArg(iv) : ""]);
    },
    rsaEncrypt: function (buf, key) { return utilCall("rsaEncrypt", [cryptoArg(buf), toStr(key)]); },
    randomBytes: function (n) { return utilCall("randomBytes", [n]); },
  };
  lx.utils.buffer = {
    from: bufFrom,
    bufToString: function (buf, enc) { return toStr(buf, enc); },
  };
  lx.utils.zlib = {
    inflate: function (buf) { return utilCall("inflate", [bytesToB64(bytesOf(buf))]); },
    deflate: function (buf) {
      return utilCall("deflate", [typeof buf === "string" ? buf : { __lxB64: bytesToB64(bytesOf(buf)) }]);
    },
  };

  // 标准 Buffer 兼容桩（内部统一 Uint8Array 字节；hex/base64 对字节编码，不再对字符串逐字码转 hex）
  // @ts-ignore
  if (!g.Buffer) {
    g.Buffer = {
      from: bufFrom,
      alloc: function (n) { return makeBuf(new Uint8Array(Math.max(0, Number(n) || 0))); },
      concat: function (arr) {
        var list = arr || [];
        var total = 0;
        var parts = [];
        for (var i = 0; i < list.length; i++) { var u = bytesOf(list[i]); parts.push(u); total += u.length; }
        var merged = new Uint8Array(total);
        var off = 0;
        for (var j = 0; j < parts.length; j++) { merged.set(parts[j], off); off += parts[j].length; }
        return makeBuf(merged);
      },
      isBuffer: function (v) { return Boolean(v && v.__buf); },
    };
  }

  // 环境桩：很多脚本会检测 window / process
  if (!g.window) g.window = g;
  if (!g.process) {
    g.process = {
      exit: function () {},
      env: {},
      on: function () {},
      nextTick: function (fn) { setTimeout(fn, 0); },
    };
  }

  g.lx = lx;

  // 收到父页面消息
  window.addEventListener("message", function (ev) {
    // 只校验 token（ev.source 在 opaque origin 下不可靠）
    var msg = ev.data;
    if (!msg || msg.__lx !== tk) return;
    if (msg.type === "ping") {
      send("pong", {});
      return;
    }
    if (msg.type === "init") {
      g.__lx_currentScriptInfo = msg.payload;
      try {
        // 🔴 不用 new Function / eval：主窗口 CSP 是 script-src 'self' 'unsafe-inline'，
        //    没有 unsafe-eval，会把第三方音源脚本全部拦死。
        //    改成创建 script 元素注入：属于 unsafe-inline 允许的内联脚本，
        //    不需要放开 eval；用 text 属性而非 innerHTML，脚本里含 HTML 结束标记也不会截断。
        var userScript = document.createElement("script");
        userScript.text = msg.payload.rawScript;
        (document.head || document.documentElement).appendChild(userScript);
      } catch (e) {
        send("initError", String((e && e.message) || e));
      }
      return;
    }
    if (msg.type === "request") {
      var requestKey = msg.payload.requestKey;
      var data = msg.payload.data;
      if (!handlers.request) {
        send("response", { requestKey: requestKey, ok: false, message: "Request event is not defined" });
        return;
      }
      var p;
      try {
        p = handlers.request({ source: data.source, action: data.action, info: data.info });
      } catch (e) {
        send("response", { requestKey: requestKey, ok: false, message: String((e && e.message) || e) });
        return;
      }
      if (!p || typeof p.then !== "function") {
        send("response", { requestKey: requestKey, ok: false, message: "Request handler must return a Promise" });
        return;
      }
      p.then(function (resp) {
        send("response", { requestKey: requestKey, ok: true, result: resp });
      }).catch(function (e) {
        send("response", { requestKey: requestKey, ok: false, message: String((e && e.message) || e) });
      });
      return;
    }
    if (msg.type === "httpResult") {
      var cb = callbacks[msg.payload.id];
      if (!cb) return;
      delete callbacks[msg.payload.id];
      if (msg.payload.err) {
        cb(new Error(msg.payload.err), null, null);
      } else {
        // 洛雪 request 的回调签名：(err, resp{statusCode,statusMessage,headers,body}, body)
        // Rust sources_http 返回 {statusCode, headers, bytes, raw} → 这里补上 body/statusMessage
        var r = msg.payload.resp || {};
        var ct = "";
        try {
          var hd = r.headers || {};
          ct = hd["content-type"] || hd["Content-Type"] || "";
        } catch (e) {}
        var isBinBody = /image|audio|video|octet-stream|zip|gzip|pdf/i.test(String(ct));
        var bodyVal = isBinBody && r.rawBase64 ? makeBuf(b64ToBytes(r.rawBase64)) : (r.raw !== undefined ? r.raw : "");
        var norm = {
          statusCode: r.statusCode,
          statusMessage: "",
          headers: r.headers || {},
          body: bodyVal,
          rawBase64: r.rawBase64 || "",
        };
        cb(null, norm, norm.body);
      }
      return;
    }
    if (msg.type === "utilResult") {
      var ucb = callbacks[msg.payload.id];
      if (!ucb) return;
      delete callbacks[msg.payload.id];
      if (msg.payload.err) ucb.reject(new Error(msg.payload.err));
      else if (msg.payload.value && typeof msg.payload.value === "object" && msg.payload.value.__lxB64) {
        ucb.resolve(makeBuf(b64ToBytes(msg.payload.value.__lxB64)));
      } else ucb.resolve(msg.payload.value);
    }
  });

  // 初始化前任何未捕获错误 → initError（与洛雪一致）
  g.addEventListener("error", function (e) {
    if (isInited) return;
    send("initError", String((e && e.message) || "脚本执行错误"));
  });
  g.addEventListener("unhandledrejection", function (e) {
    if (isInited) return;
    var r = e && e.reason;
    send("initError", String((r && r.message) || r || "脚本 Promise 未捕获"));
  });

  // 脚本里如果访问 window.lx（桌面版旧写法），等价于 globalThis.lx
  g.window = g;
}`;

/**
 * 启动/切换自定义音源（单实例）。返回 inited 声明的 sources（与白名单求交后的）。
 */
export async function start(id: string): Promise<RuntimeStatus> {
  stop(); // stop 内部递增 runGen，使所有在飞旧 start 失效
  const gen = runGen;
  setStatus({ state: "loading" });
  const myToken = rand();
  token = myToken;

  let script: { name?: string; description?: string; version?: string; author?: string; homepage?: string; script?: string } | null = null;
  try {
    script = await api.sourcesScript(id);
  } catch (e) {
    if (gen !== runGen) return currentStatus();
    setStatus({ state: "error", message: "读取音源脚本失败：" + String((e as Error).message || e) });
    return status;
  }
  if (gen !== runGen) return currentStatus();
  if (!script || !script.script) {
    setStatus({ state: "error", message: "音源不存在" });
    return status;
  }
  scriptName = script.name || "";

  const iframeEl = document.createElement("iframe");
  iframeEl.setAttribute("sandbox", "allow-scripts");
  iframeEl.setAttribute("aria-hidden", "true");
  // 🔴 不用 display:none：部分引擎对 display:none 的 iframe 不执行脚本/不触发 load
  iframeEl.style.cssText = "position:fixed;left:-9999px;top:0;width:1px;height:1px;border:0;opacity:0;pointer-events:none";
  iframeEl.title = "aurora-source-sandbox";
  // 🔴 顺序很重要：sandbox="allow-scripts"（无 allow-same-origin）新建时是 opaque origin，
  //    此时读 `contentDocument` 可能为 null（原实现因此误报「沙箱初始化失败」）。
  //    srcdoc 必须在 append 之前设好；不读 contentDocument，只靠 postMessage 通信。
  // 桥脚本里含 </script> 或 </ 序列会提前闭合标签 —— 这里没有，但加一层保险：
  const bridgeCode = buildBridge(myToken);
  // 局部诊断计数（不再往主窗口 window 写 __src* 调试字段）
  const diag = { pong: false, raw: false, rawErr: "", initErr: "", len: bridgeCode.length };
  const probe = '<scr' + 'ipt>try{parent.postMessage({__lx:' + JSON.stringify(myToken) + ',type:"raw"},"*")}catch(e){parent.postMessage({__lx:' + JSON.stringify(myToken) + ',type:"rawerr",payload:String(e)},"*")}</scr' + 'ipt>';
  // 🔴 用 srcdoc（内联脚本，Chromium + 当前 CSP 实测可执行）：
  //    srcdoc 明确继承父文档 CSP，inline script 在 unsafe-inline 下可运行。
  // 🔴🔴 打包版必须禁用 Tauri 对 script-src 的 nonce/hash 注入（tauri.conf.json:
  //    security.dangerousDisableAssetCspModification: ["script-src"]）。
  //    CSP Level 3 规定：script-src 一旦出现 nonce/hash，'unsafe-inline' 就被忽略；
  //    而 Tauri 打包版默认会往 CSP 里加 'nonce-xxx' 并只给静态 <script> 标签加 nonce，
  //    导致 iframe srcdoc 里动态写的桥/探针/用户脚本全部被拦
  //    （症状：raw=false pong=false、报「音源初始化超时（15s）」，dev 走 vite 无 CSP 头所以正常）。
  //    data: URL 同样继承父 CSP 的非 inline 规则，同样会被拦，不能作为兜底。
  const html = '<!doctype html><html><head><meta charset="utf-8"></head><body>' + probe + '<scr' + 'ipt>' + bridgeCode + '</scr' + 'ipt></body></html>';
  try {
    iframeEl.srcdoc = html;
  } catch (e) {
    iframeEl.src = "data:text/html;charset=utf-8," + encodeURIComponent(html);
  }
  document.body.appendChild(iframeEl);
  iframe = iframeEl;

  const ready = new Promise<Record<string, unknown>>((resolve, reject) => {
    readyResolvers = { resolve, reject };
  });
  let iframeLoaded = false;
  let postedInit = false;
  readyTimer = window.setTimeout(() => {
    if (readyResolvers && gen === runGen) {
      const d = `loaded=${iframeLoaded} postedInit=${postedInit} pong=${diag.pong} scriptBytes=${diag.len} raw=${diag.raw} rawErr=${diag.rawErr} err=${diag.initErr} dev=${(import.meta as any).env?.DEV === true}`;
      const r = readyResolvers;
      readyResolvers = null;
      r.reject(new Error(`音源初始化超时（15s）[${d}]`));
    }
  }, 15000);

  const currentListener = (ev: MessageEvent) => {
    const msg = ev.data;
    // 校验 token + 来源 WindowProxy 必须是本实例 iframe（防止旧 iframe 消息串到新实例）
    if (!msg || msg.__lx !== myToken || iframe !== iframeEl) return;
    if (ev.source && ev.source !== iframeEl.contentWindow) return;
    if (msg.type === "raw") {
      diag.raw = true;
      return;
    }
    if (msg.type === "rawerr") {
      diag.rawErr = String(msg.payload || "").slice(0, 120);
      return;
    }
    if (msg.type === "pong") {
      diag.pong = true;
      return;
    }
    if (msg.type === "inited") {
      window.clearTimeout(readyTimer);
      const p = msg.payload || {};
      const sources = (p && p.sources) || {};
      setStatus({ state: "ready", sources });
      void api.sourcesHealthReport(id, { kind: "init_ok" }).catch(() => {});
      void api.sourcesSetDeclared(sources).catch((e) => console.warn("[sources] 回传声明失败", e));
      const r = readyResolvers;
      readyResolvers = null;
      r?.resolve(sources);
      return;
    }
    if (msg.type === "initError") {
      diag.initErr = String(msg.payload || "").slice(0, 120);
      window.clearTimeout(readyTimer);
      setStatus({ state: "error", message: String(msg.payload) });
      readyResolvers?.reject(new Error(String(msg.payload)));
      readyResolvers = null;
      return;
    }
    if (msg.type === "updateAlert") {
      const log = String(msg.payload?.log || "");
      const updateUrl = msg.payload?.updateUrl ? String(msg.payload.updateUrl) : null;
      setStatus({ ...status, message: log.slice(0, 200) });
      // 推给后端：按当前音源的 allowShowUpdateAlert 决定是否收下，前端轮询取走弹窗
      void api.sourcesAlertPush(scriptName || "", log, updateUrl).catch((e) => console.warn("[sources] alert push 失败", e));
      return;
    }
    if (msg.type === "http") {
      const { id: hid, url, opts } = msg.payload || {};
      const targetWin = iframeEl.contentWindow;
      void api
        .sourcesHttp(url, opts || {})
        .then((resp) => {
          targetWin?.postMessage({ __lx: myToken, type: "httpResult", payload: { id: hid, resp } }, "*");
        })
        .catch((e) => {
          targetWin?.postMessage({ __lx: myToken, type: "httpResult", payload: { id: hid, err: String(e) } }, "*");
        });
      return;
    }
    if (msg.type === "util") {
      const { id: uid, op, args } = msg.payload || {};
      const targetWin = iframeEl.contentWindow;
      void api
        .sourcesCrypto(op, args || [])
        .then((value) => targetWin?.postMessage({ __lx: myToken, type: "utilResult", payload: { id: uid, value } }, "*"))
        .catch((e) => targetWin?.postMessage({ __lx: myToken, type: "utilResult", payload: { id: uid, err: String(e) } }, "*"));
      return;
    }
    if (msg.type === "response") {
      const { requestKey, ok, result, message } = msg.payload || {};
      const pending = pendingByKey.get(requestKey);
      if (!pending) return;
      pendingByKey.delete(requestKey);
      window.clearTimeout(pending.timer);
      if (ok) pending.resolve(result);
      else pending.reject(new Error(message || "脚本取链失败"));
    }
  };
  messageListener = currentListener;
  window.addEventListener("message", messageListener);

  // 等 iframe 载入 srcdoc 后发 init（带原始脚本）
  await new Promise<void>((resolve) => {
    iframeEl.addEventListener("load", () => {
      iframeLoaded = true;
      resolve();
    }, { once: true });
    // 兜底：load 因异常未触发时 3s 也放行尝试 postMessage（超时仍由 readyTimer 15s 把关）
    window.setTimeout(resolve, 3000);
  });
  if (gen !== runGen || iframe !== iframeEl) return currentStatus();
  // 初始化前的未捕获错误 → 判初始化失败（与洛雪一致）。
  // 沙箱 iframe 的 error 事件跨源拿不到，改在 bridge 里挂 window.onerror 发 initError。

  // 初始化前错误：iframe 内的 window.onerror 通过 message 捕获（见 bridge 外）
  postedInit = true;
  // 先 ping：iframe 内的桥收到后回 pong（诊断用，无副作用）
  postToIframe({ __lx: myToken, type: "ping" });
  // 1.5s 后再 ping 一次（桥若加载慢，第二次能回）
  window.clearTimeout(pingTimer);
  pingTimer = window.setTimeout(() => {
    if (gen === runGen && iframe === iframeEl && status.state === "loading") {
      postToIframe({ __lx: myToken, type: "ping" });
    }
  }, 1500);
  postToIframe({
    __lx: myToken,
    type: "init",
    payload: {
      name: script.name,
      description: script.description,
      version: script.version,
      author: script.author,
      homepage: script.homepage,
      rawScript: script.script,
    },
  });

  try {
    await ready;
  } catch (e) {
    if (gen !== runGen) return currentStatus();
    const msg = String((e as Error).message || e);
    setStatus({ state: "error", message: msg });
    void api.sourcesHealthReport(id, { kind: "init_fail", message: msg }).catch(() => {});
  }
  return gen === runGen ? status : currentStatus();
}

function postToIframe(msg: unknown) {
  iframe?.contentWindow?.postMessage(msg, "*");
}

/** 停用/销毁当前音源（单实例） */
export function stop() {
  runGen += 1;
  window.clearTimeout(pingTimer);
  pingTimer = 0;
  if (readyResolvers) {
    const r = readyResolvers;
    readyResolvers = null;
    try { r.reject(new Error("Cancel request")); } catch { /* ignore */ }
  }
  if (messageListener) {
    window.removeEventListener("message", messageListener);
    messageListener = null;
  }
  window.clearTimeout(readyTimer);
  for (const [, p] of pendingByKey) {
    window.clearTimeout(p.timer);
    p.reject(new Error("Cancel request"));
  }
  pendingByKey.clear();
  iframe?.remove();
  iframe = null;
  scriptName = "";
  token = "";
  setStatus({ state: "idle" });
}

/**
 * 向脚本发一次取链请求。超时 = min(timeoutMs, 20000)（与洛雪一致）。
 * 未就绪直接 reject。
 */
export function sendRequest(req: ScriptRequest, timeoutMs = 20000): Promise<ScriptResult> {
  if (!iframe || status.state !== "ready") {
    return Promise.reject(new Error("自定义音源未就绪"));
  }
  const requestKey = `request__${rand()}`;
  const timeout = Math.min(timeoutMs || 20000, 20000);
  return new Promise<ScriptResult>((resolve, reject) => {
    const timer = window.setTimeout(() => {
      pendingByKey.delete(requestKey);
      reject(new Error("Cancel request"));
    }, timeout);
    pendingByKey.set(requestKey, {
      resolve: (v) => resolve({ source: req.source, action: req.action, data: v }),
      reject,
      timer,
    });
    postToIframe({
      __lx: token,
      type: "request",
      payload: { requestKey, data: req },
    });
  });
}

// ---------------------------------------------------------------- 音频质量映射

// ---------------------------------------------------------------- 运行时引导（全局只做一次）

let startedBoot = false;

/**
 * 应用启动时调用一次：
 * 1. 把 `inited` 声明回传给后端（`sources_set_declared`）；
 * 2. 起了 50ms 轮询定时器：后端 `sources_bridge_poll` 拿到取链请求 → 走 iframe 沙箱
 *    `sendRequestResponse` → `sources_bridge_respond` 回填。
 *
 * 后端 `resolve_track_with` 在启用音源时调 `runtime::call` 阻塞等这里回填。
 */
export async function bootSourcesRuntime(): Promise<void> {
  if (startedBoot) return;
  startedBoot = true;

  // 事件驱动 + 低频兜底桥：
  // - 后端 runtime::call 入队后立即 emit 到 main 的 `sources:bridge-wake`，这里收到立刻拉取（延迟 <5ms，比原 50ms 轮询更快）；
  // - 兜底定时器 500ms：只在当前存在已加载脚本（iframe != null）时才轮询，未启用音源时 0 空转 IPC；
  // - drainBridge 一次把待取队列拉空，按 slot 并发处理（保留原并发搜索行为）。
  let drainBusy = false;
  const runSlot = async (slotId: number, raw: string) => {
    let ok = true;
    let payload = "";
    try {
      const req = JSON.parse(raw) as ScriptRequest;
      const res = await sendRequest(req);
      payload = JSON.stringify(res);
    } catch (e) {
      ok = false;
      payload = String((e as Error).message || e);
    }
    await api.sourcesBridgeRespond(slotId, ok, payload).catch(() => {});
  };
  const drainBridge = async () => {
    if (drainBusy) return;
    drainBusy = true;
    try {
      for (let n = 0; n < 16; n++) {
        const polled = await api.sourcesBridgePoll();
        if (!polled) break;
        void runSlot(polled[0], polled[1]);
      }
    } catch {
      // 拉取失败静默（兜底定时器 / 下次事件会再试），不打断前端
    } finally {
      drainBusy = false;
    }
  };
  void listen("sources:bridge-wake", () => {
    void drainBridge();
  }).catch(() => {});
  window.setInterval(() => {
    if (!iframe) return;
    void drainBridge();
  }, 500);

  // 启动当前启用音源
  try {
    const st = await api.sourcesList();
    if (st.activeId) await start(st.activeId);
  } catch (e) {
    console.warn("[sources] 启动音源失败", e);
  }
}

/** 启用/切换/停用后调用：同步运行时到最新 activeId */
export async function syncActiveRuntime(activeId: string | null): Promise<void> {
  if (!activeId) {
    await api.sourcesBridgeCancel().catch(() => {});
    stop();
    await api.sourcesSetDeclared({}).catch(() => {});
    return;
  }
  await start(activeId);
}

/** 设置页用：当前启用音源的状态订阅（含未启动时） */
export function runtimeStatus(): RuntimeStatus {
  return currentStatus();
}

// ---------------------------------------------------------------- 手动「检测」（独立临时沙箱，不影响启用源）

export interface ProbeCandidate {
  musicInfo: Record<string, unknown>;
  label: string;
}

export interface ScriptInspectResult {
  ok: boolean;
  initFailed?: boolean;
  /** 全部测试因网络/候选曲目不可用而中止（未写后端状态） */
  aborted?: boolean;
  message: string;
}

const LX_TO_SOURCE_ID: Record<string, string> = {
  wy: "netease",
  kg: "kugou",
  tx: "qqmusic",
  kw: "kuwo",
  mg: "migu",
};

const PLATFORM_ORDER = ["wy", "kg", "tx", "kw", "mg"] as const;

function lxReferer(lx: string): string {
  switch (lx) {
    case "wy": return "https://music.163.com/";
    case "kg": return "https://www.kugou.com/";
    case "tx": return "https://y.qq.com/";
    case "kw": return "https://www.kuwo.cn/";
    case "mg": return "https://music.migu.cn/";
    default: return "";
  }
}

function buildMusicInfo(lx: string, trackId: string, name: string, artist: string, album: string): Record<string, unknown> {
  switch (lx) {
    case "wy": return { songmid: trackId, id: trackId, songId: trackId, name, singer: artist, album };
    case "kg": return { hash: trackId, name, singer: artist, album, songmid: trackId };
    case "tx": return { songmid: trackId, mid: trackId, name, singer: artist, album };
    case "kw": return { rid: trackId, songmid: trackId, id: trackId, name, singer: artist, album };
    case "mg": return { copyrightId: trackId, songmid: trackId, id: trackId, contentId: trackId, name, singer: artist, album };
    default: return { songmid: trackId, id: trackId, name, singer: artist, album };
  }
}

let probeCandidatesCache: { at: number; ok: boolean; byLx: Record<string, ProbeCandidate | undefined> } | null = null;

/**
 * 为手动检测准备测试曲目元信息（复用内置搜索拿 songmid/hash，与正式 `try_resolve` 的 musicInfo 一致）。
 * 内置搜索整体抛错 → 返回 `ok:false`，调用方必须中止检测（不能因本机断网误判脚本失效）。
 */
export async function fetchProbeCandidates(force = false): Promise<{ ok: boolean; byLx: Record<string, ProbeCandidate | undefined> }> {
  if (!force && probeCandidatesCache && Date.now() - probeCandidatesCache.at < 5 * 60_000) {
    return { ok: probeCandidatesCache.ok, byLx: probeCandidatesCache.byLx };
  }
  try {
    const resp = await api.musicSearch("晴天", "lossless");
    const list = Array.isArray(resp) ? resp : (resp?.results ?? []);
    const byLx: Record<string, ProbeCandidate | undefined> = {};
    for (const lx of PLATFORM_ORDER) {
      const sid = LX_TO_SOURCE_ID[lx];
      const rows = list.filter((r) => r.sourceId === sid && (r.trackId || "").trim() !== "");
      rows.sort((a, b) => (a.title === "晴天" ? 0 : 1) - (b.title === "晴天" ? 0 : 1));
      const r = rows[0];
      if (r) {
        byLx[lx] = {
          musicInfo: buildMusicInfo(lx, r.trackId, r.title || "", r.artist || "", r.album || ""),
          label: `${r.title || ""} - ${r.artist || ""}`.trim(),
        };
      }
    }
    probeCandidatesCache = { at: Date.now(), ok: true, byLx };
    return { ok: true, byLx };
  } catch {
    probeCandidatesCache = null;
    return { ok: false, byLx: {} };
  }
}

/**
 * 用**独立临时沙箱**检测指定脚本（哪怕它不是当前启用的脚本）：
 * - 独立 iframe + 独立随机 token + 按 `ev.source` 过滤消息；
 * - 不调用 `sourcesSetDeclared`、不推送 `updateAlert`，绝不干扰主运行时与当前播放/下载；
 * - 只读沙箱超时 15s、单平台取链每档 12s（最多试 2 档音质），拿到 URL 后走 Rust 严格 Range 魔数预检；
 * - `finally` 中无条件销毁 iframe 与所有监听器/定时器。
 */
export async function inspectScript(
  scriptId: string,
  candidates: Record<string, ProbeCandidate | undefined>
): Promise<ScriptInspectResult> {
  let localIframe: HTMLIFrameElement | null = null;
  let listener: ((ev: MessageEvent) => void) | null = null;
  const localPending = new Map<string, { resolve: (v: unknown) => void; reject: (e: Error) => void; timer: number }>();
  const localTimers: number[] = [];

  const cleanup = () => {
    for (const t of localTimers) window.clearTimeout(t);
    localTimers.length = 0;
    for (const [, p] of localPending) {
      window.clearTimeout(p.timer);
      try { p.reject(new Error("检测结束")); } catch { /* ignore */ }
    }
    localPending.clear();
    if (listener) {
      window.removeEventListener("message", listener);
      listener = null;
    }
    localIframe?.remove();
    localIframe = null;
  };

  try {
    const script = await api.sourcesScript(scriptId);
    if (!script || !script.script) {
      return { ok: false, aborted: true, message: "音源脚本不存在或已被删除，本次未检测" };
    }
    const myToken = rand();
    const iframeEl = document.createElement("iframe");
    iframeEl.setAttribute("sandbox", "allow-scripts");
    iframeEl.setAttribute("aria-hidden", "true");
    iframeEl.style.cssText = "position:fixed;left:-9999px;top:0;width:1px;height:1px;border:0;opacity:0;pointer-events:none";
    iframeEl.title = "aurora-source-probe-sandbox";
    const html = '<!doctype html><html><head><meta charset="utf-8"></head><body><scr' + 'ipt>' + buildBridge(myToken) + '</scr' + 'ipt></body></html>';
    try {
      iframeEl.srcdoc = html;
    } catch {
      iframeEl.src = "data:text/html;charset=utf-8," + encodeURIComponent(html);
    }
    document.body.appendChild(iframeEl);
    localIframe = iframeEl;

    let declaredSources: Record<string, { actions?: string[]; qualitys?: string[] }> = {};
    let readySettled = false;
    const ready = new Promise<Record<string, { actions?: string[]; qualitys?: string[] }>>((resolve, reject) => {
      const timer = window.setTimeout(() => {
        if (!readySettled) {
          readySettled = true;
          reject(new Error("脚本初始化超时（15s）"));
        }
      }, 15000);
      localTimers.push(timer);

      listener = (ev: MessageEvent) => {
        const msg = ev.data;
        if (!msg || msg.__lx !== myToken || localIframe !== iframeEl) return;
        if (ev.source && ev.source !== iframeEl.contentWindow) return;

        if (msg.type === "inited") {
          if (!readySettled) {
            readySettled = true;
            window.clearTimeout(timer);
            declaredSources = (msg.payload && msg.payload.sources) || {};
            resolve(declaredSources);
          }
          return;
        }
        if (msg.type === "initError") {
          if (!readySettled) {
            readySettled = true;
            window.clearTimeout(timer);
            reject(new Error(String(msg.payload || "脚本执行错误")));
          }
          return;
        }
        // 临时沙箱的 updateAlert / 其它事件全部忽略：不写主状态、不弹提示、不改后端声明
        if (msg.type === "http") {
          const { id: hid, url, opts } = msg.payload || {};
          const targetWin = iframeEl.contentWindow;
          void api
            .sourcesHttp(url, opts || {})
            .then((resp) => targetWin?.postMessage({ __lx: myToken, type: "httpResult", payload: { id: hid, resp } }, "*"))
            .catch((e) => targetWin?.postMessage({ __lx: myToken, type: "httpResult", payload: { id: hid, err: String(e) } }, "*"));
          return;
        }
        if (msg.type === "util") {
          const { id: uid, op, args } = msg.payload || {};
          const targetWin = iframeEl.contentWindow;
          void api
            .sourcesCrypto(op, args || [])
            .then((value) => targetWin?.postMessage({ __lx: myToken, type: "utilResult", payload: { id: uid, value } }, "*"))
            .catch((e) => targetWin?.postMessage({ __lx: myToken, type: "utilResult", payload: { id: uid, err: String(e) } }, "*"));
          return;
        }
        if (msg.type === "response") {
          const { requestKey, ok, result, message } = msg.payload || {};
          const p = localPending.get(requestKey);
          if (!p) return;
          localPending.delete(requestKey);
          window.clearTimeout(p.timer);
          if (ok) p.resolve(result);
          else p.reject(new Error(message || "脚本取链失败"));
        }
      };
      window.addEventListener("message", listener);
    });

    await new Promise<void>((resolve) => {
      iframeEl.addEventListener("load", () => resolve(), { once: true });
      const t = window.setTimeout(resolve, 2000);
      localTimers.push(t);
    });
    iframeEl.contentWindow?.postMessage(
      {
        __lx: myToken,
        type: "init",
        payload: {
          name: script.name,
          description: script.description,
          version: script.version,
          author: script.author,
          homepage: script.homepage,
          rawScript: script.script,
        },
      },
      "*"
    );

    const callMusicUrl = (source: string, qtype: string, musicInfo: Record<string, unknown>, timeoutMs: number): Promise<string> => {
      const requestKey = `inspect__${rand()}`;
      return new Promise<string>((resolve, reject) => {
        const timer = window.setTimeout(() => {
          localPending.delete(requestKey);
          reject(new Error(`取链超时（${Math.round(timeoutMs / 1000)}s）`));
        }, timeoutMs);
        localPending.set(requestKey, {
          resolve: (v) => {
            const url = typeof v === "string" ? v : ((v as { url?: unknown } | null)?.url);
            if (typeof url === "string" && url.trim()) resolve(url.trim());
            else reject(new Error("脚本未返回有效 URL"));
          },
          reject,
          timer,
        });
        iframeEl.contentWindow?.postMessage(
          { __lx: myToken, type: "request", payload: { requestKey, data: { source, action: "musicUrl", info: { type: qtype, musicInfo } } } },
          "*"
        );
      });
    };

    let sources: Record<string, { actions?: string[]; qualitys?: string[] }>;
    try {
      sources = await ready;
    } catch (e) {
      const msg = String((e as Error).message || e);
      await api.sourcesHealthReport(scriptId, { kind: "manual_result", initOk: false, initError: msg, results: [] }).catch(() => {});
      return { ok: false, initFailed: true, message: msg };
    }

    const declaredKeys = PLATFORM_ORDER.filter((lx) => {
      const d = sources[lx];
      if (!d) return false;
      const actions = Array.isArray(d.actions) ? d.actions : [];
      return actions.length === 0 || actions.includes("musicUrl");
    });

    if (declaredKeys.length === 0) {
      await api
        .sourcesHealthReport(scriptId, {
          kind: "manual_result",
          initOk: true,
          results: [],
        })
        .catch(() => {});
      return { ok: true, message: "脚本可加载，但未声明任何在线平台的 musicUrl 取链能力" };
    }

    // 若一个候选测试曲目都没拿到（可能搜索接口异常或全平台未收录），中止且不写状态，防误报
    const testable = declaredKeys.filter((lx) => Boolean(candidates[lx]));
    const skipped = declaredKeys.filter((lx) => !candidates[lx]);
    if (testable.length === 0) {
      return {
        ok: false,
        aborted: true,
        message: "未能获取任何平台的测试曲目（网络搜索暂不可用），已跳过本次判定，不修改音源状态",
      };
    }

    const results: Array<{ lx: string; ok: boolean; reason: string }> = [];
    let cursor = 0;
    const worker = async () => {
      while (cursor < testable.length) {
        const lx = testable[cursor++];
        const cand = candidates[lx]!;
        const d = sources[lx] || {};
        const declaredQs = Array.isArray(d.qualitys) ? d.qualitys : [];
        const chain = ["flac", "320k", "128k"].filter((q) => declaredQs.length === 0 || declaredQs.includes(q)).slice(0, 2);
        const tryQs = chain.length > 0 ? chain : ["128k"];
        let lastReason = "未返回可用链接";
        let passed = false;
        for (const q of tryQs) {
          try {
            const url = await callMusicUrl(lx, q, cand.musicInfo, 12000);
            const probe = await api.sourcesProbeAudioUrl(url, lxReferer(lx)).catch((e) => ({
              ok: false,
              format: null,
              message: String((e as Error)?.message || e),
            }));
            if (probe.ok) {
              passed = true;
              break;
            }
            lastReason = probe.message || "链接预检失败";
          } catch (e) {
            const raw = String((e as Error)?.message || e || "取链失败");
            lastReason = raw === "Cancel request" ? "取链请求超时" : raw;
          }
        }
        results.push({ lx, ok: passed, reason: passed ? "" : lastReason });
      }
    };
    await Promise.all([worker(), worker()]);

    await api
      .sourcesHealthReport(scriptId, {
        kind: "manual_result",
        initOk: true,
        results,
      })
      .catch(() => {});

    const okCount = results.filter((r) => r.ok).length;
    const skipNote = skipped.length > 0 ? `（另有 ${skipped.length} 个平台因缺少测试曲目未测）` : "";
    return {
      ok: okCount > 0,
      message:
        okCount === results.length
          ? `实测 ${results.length} 个平台全部正常出链${skipNote}`
          : okCount === 0
            ? `实测 ${results.length} 个平台全部无法出链，疑似失效，请更换其他音源（各平台原因见下方卡片）${skipNote}`
            : `${okCount}/${results.length} 个平台正常出链，部分平台异常，原因已标在下方卡片${skipNote}`,
    };
  } catch (e) {
    const msg = String((e as Error)?.message || e);
    return { ok: false, aborted: true, message: `检测未完成：${msg}` };
  } finally {
    cleanup();
  }
}

