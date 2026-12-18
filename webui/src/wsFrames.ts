export const WS_GZIP_CAP = 'ws.gzip';

const WS_BINARY_GZIP_TAG = 0x01;

/** Whether this browser can inflate server-compressed binary frames. */
export function supportsCompressedFrames(): boolean {
  return typeof DecompressionStream !== 'undefined';
}

/** Decodes a binary gateway frame: one encoding tag byte followed by gzip JSON. */
export async function decodeBinaryFrame(data: ArrayBuffer): Promise<string> {
  const bytes = new Uint8Array(data);
  if (bytes.length < 2 || bytes[0] !== WS_BINARY_GZIP_TAG) {
    throw new Error('未知的 WebSocket 二进制帧格式');
  }
  const compressed = bytes.subarray(1);
  const stream = new Blob([compressed])
    .stream()
    .pipeThrough(new DecompressionStream('gzip'));
  return new Response(stream).text();
}
