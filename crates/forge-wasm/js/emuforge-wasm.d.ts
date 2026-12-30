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
  files?: Record<string, Uint8Array | ArrayBuffer>;
  /** 4-character GPU command-packet formats the host can render (e.g. `["VEC1"]`). */
  gpuFormats?: string[];
  /** Physical viewport dimensions `[width, height]` in pixels for GPU-scaled cores. */
  viewport?: [number, number];
}

export interface PictureView {
  width: number;
  height: number;
  rgba: Uint8ClampedArray;
}

export interface GpuPacketView {
  format: string;
  width: number;
  height: number;
  bytes: Uint8Array;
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
  mountFile(name: string, data: Uint8Array | ArrayBuffer): void;
  clearMounts(): void;
  open(rom: Uint8Array | ArrayBuffer, options?: OpenOptions): Session;
  readonly readsFiles: boolean;
  openFiles(files: GameFiles, name: string, options?: OpenOptions): Session;
}

/** What `Core.openFiles()` reads from: `FileReader`, or your own. */
export interface GameFiles {
  list(): { name: string; size: number }[];
  /** Fills `into` from `offset` on before it returns, or returns `false`. */
  read(name: string, offset: number, into: Uint8Array): boolean | void;
}

export type HostFile = { name: string; size: number; url: string } | { name: string; bytes: Uint8Array | ArrayBuffer };

export class FileReader implements GameFiles {
  constructor(files: HostFile[], options?: { most?: number; ahead?: number; onWait?: (ms: number) => void });
  list(): { name: string; size: number }[];
  read(name: string, offset: number, into: Uint8Array): boolean;
}

export class Session {
  close(): void;
  setInput(player: number, buttons: number, axes?: [number, number, number, number]): void;
  setPointer(dot: [number, number] | null, buttons?: [boolean, boolean]): void;
  plug(playersMask: number): void;
  step(): void;
  picture(): PictureView;
  readonly supportsGpuPackets: boolean;
  setGpuFormats(formats: string[]): void;
  setViewport(width: number, height: number): void;
  gpuPacket(): GpuPacketView | null;
  gpuFeedback(format: string, bytes: Uint8Array | ArrayBuffer): void;
  sound(): SoundView;
  aspect(): number;
  frameRate(): number;
  saveState(): Uint8Array;
  loadState(bytes: Uint8Array | ArrayBuffer): void;
  saveData(): Uint8Array | null;
  loadSaveData(bytes: Uint8Array | ArrayBuffer): boolean;
  card(port: number): Uint8Array | null;
  loadCard(port: number, bytes: Uint8Array | ArrayBuffer): boolean;
  cardDirty(port: number): boolean;
  insertDisc(bytes: Uint8Array | ArrayBuffer): void;
  readonly readsFiles: boolean;
  insertDiscFiles(files: GameFiles, name: string): void;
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

export interface GamepadInput {
  buttons: number;
  axes: [number, number, number, number];
}

export interface MapGamepadOptions {
  /** Select the Nth connected gamepad (`0..3`); omit to OR all connected pads together. */
  player?: number;
  /** Analog stick / hat axis threshold for directional buttons (default `0.4`). */
  deadzone?: number;
}

export function mapGamepad(
  hello: CoreHello | CoreButton[],
  gamepads?: ArrayLike<Gamepad | null> | null,
  options?: MapGamepadOptions,
): GamepadInput;

export interface AudioPlayerOptions {
  /** Target ring-buffer cushion in milliseconds (default `60`). */
  targetMs?: number;
  /** Initial prefill before audio output begins in milliseconds (default `32`). */
  primeMs?: number;
  /** Maximum smooth rate adjustment fraction for clock-skew absorption (default `0.006`). */
  maxRateAdjust?: number;
  /** Initial output volume `0..1` (default `1.0`). */
  volume?: number;
  /** Destination node (default `audioCtx.destination`). */
  destination?: AudioNode;
}

export interface AudioPlayer {
  readonly mode: "worklet" | "script" | "none";
  readonly gain: GainNode;
  push(sound: SoundView): void;
  clear(): void;
  setVolume(volume: number): void;
  resume(): Promise<void>;
  close(): void;
}

export function createAudioPlayer(
  audioCtx: AudioContext,
  options?: AudioPlayerOptions,
): Promise<AudioPlayer>;
