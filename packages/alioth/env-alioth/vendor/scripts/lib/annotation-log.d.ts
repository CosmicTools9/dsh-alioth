export interface AnnotationLogWriterOptions {
  logPath?: string;
  maxBytes?: number | string;
  environment?: string;
  namespace?: string;
  version?: string;
  source?: string;
}

export interface AnnotationLogWriter {
  logPath: string;
  maxBytes: number;
  environment: string;
  namespace: string;
  version: string;
  append(
    annotation: Record<string, unknown>,
    extra?: Record<string, unknown>,
  ): Record<string, unknown>;
}

export const DEFAULT_ANNOTATION_LOG_MAX_BYTES: number;
export function defaultAnnotationLogPath(): string;
export function parseAnnotationLogMaxBytes(value: unknown): number;
export function appendAnnotationLogLine(
  logPath: string,
  record: Record<string, unknown>,
  maxBytes?: number,
): number;
export function createAnnotationLogWriter(
  options?: AnnotationLogWriterOptions,
): AnnotationLogWriter;
