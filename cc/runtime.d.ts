// What a `#!` script gets from pocket-quickjs: the globals and modules cc uses,
// typed as the runtime provides them, not as Node does.

declare const process: {
  readonly argv: string[];
  readonly env: Record<string, string>;
  cwd(): string;
  exit(code?: number): never;
  readonly stdout: { write(data: string | Uint8Array): boolean };
  readonly stderr: { write(data: string | Uint8Array): boolean };
};

type Encoding = "utf8" | "base64" | "latin1";

interface Buffer extends Uint8Array {
  toString(encoding?: Encoding): string;
}

declare const Buffer: {
  from(data: string, encoding?: Encoding): Buffer;
  from(data: ArrayBuffer | Uint8Array): Buffer;
};

// A host tool call; resolves to the tool's result.
declare function call(name: string, args: unknown): Promise<any>;

declare module "node:fs" {
  export function readFileSync(path: string): Buffer;
  export function writeFileSync(path: string, data: Uint8Array | string): void;
  export function existsSync(path: string): boolean;
  export function mkdirSync(path: string, options?: { recursive?: boolean }): void;
  export function chmodSync(path: string, mode: number): void;
  export function unlinkSync(path: string): void;
}

declare module "node:child_process" {
  type Stdio = "pipe" | "inherit" | "ignore";
  export function spawnSync(
    file: string,
    args: string[],
    options?: { stdio?: Stdio | Stdio[]; cwd?: string },
  ): { status: number | null; error?: Error };
}
