import type { GpuPacketView } from "./emuforge-wasm.js";

export const VEC1_HEADER_BYTES: 48;
export const VEC1_SEGMENT_BYTES: 32;
export const VEC1_FLAG_CLEAR_PERSISTENCE: 1;

export interface Vec1Header {
  magic: "VEC1";
  version: number;
  flags: number;
  clearPersistence: boolean;
  segmentCount: number;
  maxCoord: number;
  persistence: number;
  brightnessScale: number;
  lineRadius: number;
  bloomLevel: number;
  phosphor: [number, number, number];
}

export interface DecodedOverlay {
  width: number;
  height: number;
  rgba: Uint8Array;
}

export interface GpuPresenterOptions {
  prefer?: "auto" | "webgpu" | "webgl2";
  powerPreference?: "low-power" | "high-performance";
  preserveDrawingBuffer?: boolean;
  onFeedback?: ((format: string, bytes: Uint8Array) => void) | null;
}

export interface GpuFormatRenderer {
  resize?(width: number, height: number): void;
  setOverlay?(image: DecodedOverlay | null | undefined, opacity?: number): void;
  setFeedbackHandler?(fn: ((format: string, bytes: Uint8Array) => void) | null): void;
  present(packet: GpuPacketView): unknown;
  destroy?(): void;
}

export interface WebGpuRendererContext {
  canvas: HTMLCanvasElement | OffscreenCanvas;
  device: GPUDevice;
  context: GPUCanvasContext;
  format: GPUTextureFormat;
  width: number;
  height: number;
  onFeedback?: ((format: string, bytes: Uint8Array) => void) | null;
}

export interface WebGl2RendererContext {
  canvas: HTMLCanvasElement | OffscreenCanvas;
  gl: WebGL2RenderingContext;
  width: number;
  height: number;
  onFeedback?: ((format: string, bytes: Uint8Array) => void) | null;
}

export interface GpuRendererFactories {
  webgpu?: (ctx: WebGpuRendererContext) => GpuFormatRenderer;
  webgl2?: (ctx: WebGl2RendererContext) => GpuFormatRenderer;
}

export function registerGpuRenderer(format: string, factories: GpuRendererFactories): void;
export function registeredGpuFormats(backend?: "webgpu" | "webgl2"): string[];

export interface GpuPresenter {
  readonly backend: "webgpu" | "webgl2";
  readonly supportedFormats: string[];
  resize(width: number, height: number): void;
  setOverlay(image: DecodedOverlay | null | undefined, opacity?: number): void;
  setFeedbackHandler(fn: ((format: string, bytes: Uint8Array) => void) | null): void;
  snapshot(): HTMLCanvasElement | OffscreenCanvas | null;
  captureCanvas(maxWidth?: number): HTMLCanvasElement | OffscreenCanvas | null;
  captureBlob(maxWidth?: number, mimeType?: string): Promise<Blob | null>;
  captureNextFrame(maxWidth?: number): Promise<HTMLCanvasElement | OffscreenCanvas | null>;
  present(packet: GpuPacketView): unknown;
  destroy(): void;
}

export function parseVec1Header(bytes: Uint8Array | DataView): Vec1Header;
export function decodeOvrOverlay(bytes: Uint8Array | ArrayBuffer): DecodedOverlay;
export function decodeOverlayFile(
  fileOrBytes: Blob | Uint8Array | ArrayBuffer,
  name?: string,
  targetWidth?: number,
  targetHeight?: number,
): Promise<DecodedOverlay>;
export function createGpuPresenter(
  canvas: HTMLCanvasElement | OffscreenCanvas,
  options?: GpuPresenterOptions,
): Promise<GpuPresenter | null>;
