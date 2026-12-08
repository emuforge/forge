export class EmuforgeError extends Error {
  readonly code: string;
  constructor(code: string, text?: string);
}

export interface CoreSetting {
  id: string;
  name: string;
  owner: "core" | "app";
  kind: "toggle" | "choice" | "range";
  choices?: string[];
  min?: number;
  max?: number;
  step?: number;
  unit?: string;
  default: boolean | string | number;
  value?: boolean | string | number;
  at_reset: boolean;
}

export interface CoreButton {
  name: string;
  pad: string;
}

export interface CoreHello {
  interface: string;
  emulator: {
    name: string;
    version: string;
    commit: string | null;
    files: string[];
  };
  buttons: CoreButton[];
  settings: CoreSetting[];
  calls: string[];
  events: string[];
}

export interface OpenOptions {
  name?: string;
  settings?: Record<string, boolean | string | number>;
  time?: number;
}

export interface PictureView {
  width: number;
  height: number;
  rgba: Uint8ClampedArray;
}

export interface SoundView {
  frames: number;
  rate: number;
  pcm: Int16Array;
}

export function loadCore(
  source: string | URL | Response | ArrayBuffer | ArrayBufferView | WebAssembly.Module,
): Promise<Core>;

export class Core {
  readonly hello: CoreHello;
  readonly memory: WebAssembly.Memory;
  setTime(seconds: number): void;
  open(rom: Uint8Array | ArrayBuffer, options?: OpenOptions): Session;
}

export class Session {
  close(): void;
  setInput(player: number, buttons: number, axes?: [number, number, number, number]): void;
  setPointer(dot: [number, number] | null, buttons?: [boolean, boolean]): void;
  plug(playersMask: number): void;
  step(): void;
  picture(): PictureView;
  sound(): SoundView;
  aspect(): number;
  frameRate(): number;
  saveState(): Uint8Array;
  loadState(bytes: Uint8Array | ArrayBuffer): void;
  saveData(): Uint8Array | null;
  loadSaveData(bytes: Uint8Array | ArrayBuffer): boolean;
  saveDataDirty(): boolean;
  call(message: Record<string, unknown> | string): unknown;
  nextEvent(): Record<string, unknown> | null;
  drainEvents(): Record<string, unknown>[];
  info(): Record<string, unknown>;
  settings(): CoreSetting[];
  set(setting: string, value: boolean | string | number): { waits: boolean };
  reset(hard?: boolean): { how: "button" | "power" };
  memory(): Array<{ name: string; size: number; about: string }>;
  readMemory(region: string, address: number, length: number): { data: string };
  writeMemory(region: string, address: number, dataHex: string): { written: number };
}
