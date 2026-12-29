import type { Server } from "node:net";

export interface PgUnixRelayOptions {
  readonly listenHost?: string;
  readonly listenPort?: number;
  readonly unixSocket: string;
}

export function startPgUnixRelay(options: PgUnixRelayOptions): Promise<Server>;
