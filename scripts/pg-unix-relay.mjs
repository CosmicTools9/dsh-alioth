#!/usr/bin/env node
/**
 * Tiny TCP -> PostgreSQL Unix-socket relay for rootless Docker deployments.
 *
 * Rootless Docker `--network host` puts the container inside a separate network
 * namespace, so host loopback `127.0.0.1:5432` is unreachable from the container.
 * A deployment that mounts the host PG socket directory (e.g. `-v /tmp:/run/hostpg:ro`)
 * can run this relay inside the container netns and use a normal TCP DSN such as
 * `postgres://isahl@127.0.0.1:15432/dsh_alioth_web` whose URL host is non-empty
 * (AppAgent bridge / sqlx / pg reject or misparse URLs with an empty `host`).
 *
 * Auth stays on the PostgreSQL side (Unix socket peer auth / pg_hba); the relay
 * only moves bytes between one TCP connection and one Unix socket connection.
 */
import net from 'node:net'
import { pathToFileURL } from 'node:url'

export function startPgUnixRelay({ listenHost = '127.0.0.1', listenPort = 15432, unixSocket }) {
  if (!unixSocket) throw new Error('pg-unix-relay: unixSocket is required')
  const server = net.createServer((tcp) => {
    const up = net.createConnection(unixSocket)
    tcp.on('error', () => { up.destroy() })
    up.on('error', () => { tcp.destroy() })
    tcp.on('close', () => { up.destroy() })
    up.on('close', () => { tcp.destroy() })
    tcp.pipe(up)
    up.pipe(tcp)
  })
  return new Promise((resolve, reject) => {
    const onError = (err) => reject(err)
    server.once('error', onError)
    server.listen(listenPort, listenHost, () => {
      server.off('error', onError)
      server.on('error', (err) => { console.error('pg-unix-relay server error:', err.message) })
      resolve(server)
    })
  })
}

const isMain = process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href
if (isMain) {
  const listenHost = process.env.PG_RELAY_LISTEN_HOST || '127.0.0.1'
  const listenPort = Number(process.env.PG_RELAY_LISTEN_PORT || 15432)
  const unixSocket = process.env.PG_RELAY_UNIX_SOCKET || '/run/hostpg/.s.PGSQL.5432'
  startPgUnixRelay({ listenHost, listenPort, unixSocket }).then((server) => {
    console.log(`pg-unix-relay: listening on ${listenHost}:${server.address().port} -> ${unixSocket}`)
    for (const sig of ['SIGTERM', 'SIGINT']) {
      process.on(sig, () => { server.close(() => process.exit(0)) })
    }
  }).catch((err) => {
    console.error('pg-unix-relay: failed to start:', err.message)
    process.exit(1)
  })
}
