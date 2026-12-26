#!/usr/bin/env bun
/**
 * dev-connection-proxy.ts —— dev 层 Gateway BE 公口连接代理（add-dev-connection-proxy）
 *
 * 语义（照抄 nocobase v3 connection-proxy.mjs，66 行原型的等价移植）：
 * 公共端口由本代理持有，后端实际监听内部端口；**只重试 TCP 连接建立**
 * （目标 ECONNREFUSED → 固定间隔重试、上限 connect-timeout）——此时没有任何请求
 * 字节到达过后端，因此绝不会重放 API mutation 或已升级的连接；字节只在双方就绪
 * 后 pipe，绝不缓冲。后端重启窗口内新连接挂起等待而非 502/CONNREFUSED。
 *
 * 契约（openspec/changes/add-dev-connection-proxy/specs/dev-connection-proxy/spec.md）：
 *   · backend-restart-connection-continuity：仅重试建连、有界、不重放；
 *   · 生命周期归本层 supervisor（unit 形态托管，RESTART=on-failure）；
 *   · 停止语义：SIGTERM/SIGINT → 立即断开全部挂起客户端并关监听、退出码 0
 *     （与 supervisor stopUnit 的 TERM→5s→KILL 预算兼容——本进程无 drain 负担）。
 *
 * 用法：
 *   bun scripts/lib/dev-connection-proxy.ts --listen 127.0.0.1:<公口> --target 127.0.0.1:<内部口> \
 *        [--retry-ms 50] [--connect-timeout-ms 30000]
 *   bun scripts/lib/dev-connection-proxy.ts --self-test
 *
 * 运行时：Bun 或 Node ≥18（仅 node:net / node:timers，无其他依赖）。
 */

import net from "node:net";

interface ProxyOptions {
  listenHost: string;
  listenPort: number;
  targetHost: string;
  targetPort: number;
  connectTimeoutMs: number;
  retryMs: number;
}

interface ProxyHandle {
  close(): Promise<void>;
}

/** 建连代理核心（nocobase 语义等价实现）。返回句柄供停止/自测使用。 */
export function createConnectionProxy(options: ProxyOptions): Promise<ProxyHandle> {
  const { listenHost, listenPort, targetHost, targetPort, connectTimeoutMs, retryMs } = options;
  const clients = new Set<net.Socket>();
  const server = net.createServer((client) => {
    clients.add(client);
    // 目标就绪前：**显式缓冲**客户端字节（不丢、不重放）。
    // 历史实现用 `pause()` + 建连后 `pipe()+resume()`：Bun 下已 pause 的 socket 在 pipe 前
    // 到达的数据会被丢弃 ⇒ 后端收不到请求头、actix 按 `client_request_timeout` 回 408
    // （2026-11-10 实测：经代理 9005 恒 408，直连 19005 正常）。
    const pending: Buffer[] = [];
    let ready = false;
    let upstream: net.Socket | null = null;
    let retry: NodeJS.Timeout | null = null;
    const connectDeadline = setTimeout(() => client.destroy(), connectTimeoutMs);
    client.on("data", (chunk: Buffer) => {
      if (ready) return; // ready 后由上面注册的转发监听处理
      pending.push(chunk);
    });
    const connect = () => {
      if (client.destroyed) return;
      const socket = net.connect({ host: targetHost, port: targetPort });
      upstream = socket;
      let connected = false;
      socket.once("connect", () => {
        if (client.destroyed) {
          socket.destroy();
          return;
        }
        connected = true;
        clearTimeout(connectDeadline);
        ready = true;
        for (const chunk of pending.splice(0)) socket.write(chunk);
        client.on("data", (chunk: Buffer) => socket.write(chunk));
        socket.pipe(client);
      });
      socket.once("error", (error: NodeJS.ErrnoException) => {
        socket.destroy();
        if (!connected && error.code === "ECONNREFUSED" && !client.destroyed) {
          // 目标未监听（重启窗口）→ 只重试建连；无字节已到达后端 ⇒ 无重放面
          retry = setTimeout(connect, retryMs);
        } else {
          client.destroy();
        }
      });
    };
    client.on("error", () => client.destroy());
    client.once("close", () => {
      clearTimeout(connectDeadline);
      if (retry) clearTimeout(retry);
      upstream?.destroy();
      clients.delete(client);
    });
    connect();
  });
  return new Promise<ProxyHandle>((resolve, reject) => {
    server.once("error", reject);
    server.listen(listenPort, listenHost, () => {
      server.off("error", reject);
      resolve({
        close: () => {
          for (const client of clients) client.destroy();
          return new Promise<void>((resolveClose) => server.close(() => resolveClose()));
        },
      });
    });
  });
}

// ───────────────────────────── CLI ─────────────────────────────

function parseEndpoint(value: string): { host: string; port: number } {
  // host:port；host 缺省 127.0.0.1。IPv6 不在 dev 槽位域（DEPLOY .env 均为 IPv4/localhost），不支持。
  const idx = value.lastIndexOf(":");
  if (idx <= 0) throw new Error(`端点须为 host:port 形态：${value}`);
  const port = Number(value.slice(idx + 1));
  if (!Number.isInteger(port) || port <= 0 || port > 65535) throw new Error(`端口非法：${value}`);
  const host = value.slice(0, idx) || "127.0.0.1";
  return { host, port };
}

async function runProxy(argv: string[]): Promise<number> {
  const opt = (name: string): string | undefined => {
    for (let i = 0; i < argv.length; i++) {
      if (argv[i] === name) return argv[i + 1];
      if (argv[i].startsWith(`${name}=`)) return argv[i].slice(name.length + 1);
    }
    return undefined;
  };
  const listen = opt("--listen");
  const target = opt("--target");
  if (!listen || !target) {
    console.error("用法：dev-connection-proxy.ts --listen <host:port> --target <host:port> [--retry-ms N] [--connect-timeout-ms N]");
    return 2;
  }
  const listenEp = parseEndpoint(listen);
  const targetEp = parseEndpoint(target);
  const retryMs = Number(opt("--retry-ms") ?? "50");
  const connectTimeoutMs = Number(opt("--connect-timeout-ms") ?? "30000");
  if (!Number.isFinite(retryMs) || retryMs <= 0 || !Number.isFinite(connectTimeoutMs) || connectTimeoutMs <= 0) {
    console.error("❌ --retry-ms / --connect-timeout-ms 须为正整数");
    return 2;
  }
  await createConnectionProxy({
    listenHost: listenEp.host,
    listenPort: listenEp.port,
    targetHost: targetEp.host,
    targetPort: targetEp.port,
    connectTimeoutMs,
    retryMs,
  });
  console.error(`[conn-proxy] listening ${listenEp.host}:${listenEp.port} → ${targetEp.host}:${targetEp.port}（retry=${retryMs}ms, timeout=${connectTimeoutMs}ms）`);
  const shutdown = (signal: string) => {
    console.error(`[conn-proxy] ${signal} → exit`);
    process.exit(0); // 挂起客户端由进程退出统一断开（无 drain 负担，见头注停止语义）
  };
  process.on("SIGTERM", () => shutdown("SIGTERM"));
  process.on("SIGINT", () => shutdown("SIGINT"));
  await new Promise<void>(() => undefined); // 常驻
  return 0;
}

// ───────────────────────────── self-test ─────────────────────────────

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 内核分配一个空闲临时口（探针监听后立刻释放）。 */
function pickPort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.listen(0, "127.0.0.1", () => {
      const addr = probe.address() as net.AddressInfo;
      probe.close(() => resolve(addr.port));
    });
    probe.once("error", reject);
  });
}

/**
 * 临时 TCP 回显后端（自测用）：收到的字节原样回显；**固定端口**可停/重启
 * （模拟 BE 重启窗口：同口重绑）。stop() 销毁既有连接 = 后端进程退出的等价面。
 */
function spawnEchoBackend(port: number): { start(): Promise<void>; stop(): Promise<void> } {
  let server: net.Server | null = null;
  const sockets = new Set<net.Socket>();
  return {
    start: async () => {
      // 同口重绑在 macOS 上可能瞬时 EADDRINUSE（前一个 listener 完全释放前）——短退避重试
      for (let attempt = 0; ; attempt += 1) {
        try {
          await new Promise<void>((resolve, reject) => {
            server = net.createServer((socket) => {
              sockets.add(socket);
              socket.on("data", (chunk) => socket.write(chunk));
              socket.on("close", () => sockets.delete(socket));
            });
            server.once("error", reject);
            server.listen(port, "127.0.0.1", () => {
              server?.off("error", reject);
              resolve();
            });
          });
          return;
        } catch (error) {
          if (attempt >= 10 || (error as NodeJS.ErrnoException).code !== "EADDRINUSE") throw error;
          await delay(50);
        }
      }
    },
    stop: async () => {
      const current = server;
      server = null;
      for (const socket of sockets) socket.destroy();
      sockets.clear();
      if (!current) return;
      await new Promise<void>((resolve) => current.close(() => resolve()));
      // Bun 的 close 回调可能先于内核解绑完成 ⇒ 轮询确认端口已拒绝连接（ECONNREFUSED），
      // 否则紧接着的 start() 同口重绑会 EADDRINUSE（实测 500ms 重试仍失败）。
      for (let i = 0; i < 40; i += 1) {
        const refused = await new Promise<boolean>((resolve) => {
          const probe = net.connect({ host: "127.0.0.1", port });
          probe.once("error", (error: NodeJS.ErrnoException) => resolve(error.code === "ECONNREFUSED"));
          probe.once("connect", () => {
            probe.destroy();
            resolve(false);
          });
        });
        if (refused) return;
        await delay(50);
      }
      throw new Error(`echo 后端停止后端口 ${port} 仍被持有`);
    },
  };
}

/** 连接并等待 connect（失败 → resolve(false)，不 reject——自测按布尔断言）。 */
function connectAwait(port: number): Promise<net.Socket | null> {
  return new Promise((resolve) => {
    const client = net.connect({ host: "127.0.0.1", port });
    client.once("connect", () => resolve(client));
    client.once("error", () => resolve(null));
  });
}

async function selfTest(): Promise<number> {
  let failures = 0;
  const check = (name: string, ok: boolean, detail = "") => {
    console.error(`  ${ok ? "ok:" : "FAIL:"} ${name}${ok ? "" : ` — ${detail}`}`);
    if (!ok) failures += 1;
  };

  const backendPort = await pickPort();
  const proxyPort = await pickPort();
  const backend = spawnEchoBackend(backendPort);
  await backend.start();
  const proxyHandle = await createConnectionProxy({
    listenHost: "127.0.0.1",
    listenPort: proxyPort,
    targetHost: "127.0.0.1",
    targetPort: backendPort,
    connectTimeoutMs: 2000,
    retryMs: 20,
  });

  // ① 后端在线：字节双向透传
  {
    const client = await connectAwait(proxyPort);
    check("① 在线后端：客户端经代理建连", client !== null);
    if (client) {
      const echoed = await new Promise<string>((resolve) => {
        client.write("ping-through-proxy");
        const timer = setTimeout(() => resolve(""), 1500);
        client.once("data", (chunk) => {
          clearTimeout(timer);
          resolve(chunk.toString());
        });
      });
      check("① 在线后端：字节经代理往返", echoed === "ping-through-proxy", `got=${JSON.stringify(echoed)}`);
      client.destroy();
    }
  }

  // ② 重启窗口：停后端 → 新连接不被拒（挂起）；窗口内写入的字节在后端回线后**单次**送达
  await backend.stop();
  const windowClient = await connectAwait(proxyPort);
  check("② 重启窗口：代理接受新连接（不 ECONNREFUSED）", windowClient !== null);
  let received = "";
  if (windowClient) {
    windowClient.on("data", (chunk) => {
      received += chunk.toString();
    });
    windowClient.write("during-restart-window");
    await delay(100); // 后端缺席期间保持挂起（字节停留在客户端内核缓冲，未达任何后端）
    check("② 重启窗口：挂起连接未被关闭", !windowClient.destroyed);
    await backend.start(); // 同口回绑（BE 重启等价面）
    windowClient.write("after-restart");
    await delay(250);
    check(
      "② 重启窗口：窗口内写入在后端回线后单次送达且不丢",
      received.includes("during-restart-window") && received.endsWith("after-restart"),
      `received=${JSON.stringify(received)}`,
    );
    const replayCount = received.split("during-restart-window").length - 1;
    check("② 重启窗口：无重复送达（不重放）", replayCount === 1, `replays=${replayCount}`);
    windowClient.destroy();
  }

  // ③ 既有连接随旧后端退出而断开（代理不维持半开、不缓冲重放）
  // 后端此刻在线（块②回线后未停）⇒ 直接建立真实链路再停后端
  {
    const established = await connectAwait(proxyPort);
    check("③ 后端在线时建立连接", established !== null);
    if (established) {
      // 先确认链路真实就绪（回显到达 = pipe 已建立），再停后端触发 upstream 断开
      const echoed = await new Promise<boolean>((resolve) => {
        const timer = setTimeout(() => resolve(false), 1500);
        established.write("established");
        established.once("data", (chunk) => {
          clearTimeout(timer);
          resolve(chunk.toString() === "established");
        });
      });
      check("③ 链路就绪（回显可见）", echoed);
      const closed = await new Promise<boolean>((resolve) => {
        const timer = setTimeout(() => resolve(false), 1200);
        established.once("close", () => {
          clearTimeout(timer);
          resolve(true);
        });
        void backend.stop(); // upstream 断开 ⇒ 代理销毁客户端连接
      });
      check("③ 既有连接随旧后端关闭（无缓冲重放）", closed || established.destroyed);
      established.destroy();
    }
  }

  // ④ 建连重试有界：后端持续缺席 ⇒ 超时销毁等待中的客户端
  const boundedPort = await pickPort();
  const boundedHandle = await createConnectionProxy({
    listenHost: "127.0.0.1",
    listenPort: boundedPort,
    targetHost: "127.0.0.1",
    targetPort: backendPort, // 后端已停 ⇒ 持续 ECONNREFUSED
    connectTimeoutMs: 250,
    retryMs: 20,
  });
  {
    const boundedClient = await connectAwait(boundedPort);
    check("④ 有界等待：客户端先被接受", boundedClient !== null);
    const closed = await new Promise<boolean>((resolve) => {
      if (!boundedClient) {
        resolve(true);
        return;
      }
      const timer = setTimeout(() => resolve(false), 1500);
      boundedClient.once("close", () => {
        clearTimeout(timer);
        resolve(true);
      });
    });
    check("④ 建连重试有界：超时后销毁客户端", closed);
    boundedClient?.destroy();
  }
  await boundedHandle.close();
  await proxyHandle.close();

  console.error(failures === 0 ? "自检全部通过" : `自检存在失败（${failures} 项）`);
  return failures === 0 ? 0 : 1;
}

if (import.meta.main) {
  const argv = process.argv.slice(2);
  if (argv.includes("--self-test")) {
    process.exit(await selfTest());
  }
  process.exit(await runProxy(argv));
}
