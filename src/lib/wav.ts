/**
 * 极简 WAV 编码（16-bit PCM）· 纯前端零依赖
 * ---------------------------------------------------------------------------
 * 用于开场主题音「超长音频裁切」：把 AudioBuffer 里选定的一段编码成
 * `audio/wav` 的 base64 data URL，交给 Rust 的 import_boot_sound_wav_b64 落盘。
 *
 * 只处理单声道 / 立体声：立体声按下标交错成 L,R,L,R…；多声道取前两路。
 */

/** 浮点 PCM（-1..1）切片 → 16-bit PCM 交错字节 */
export function encodePcm16(buffer: AudioBuffer, startSec: number, endSec: number): Uint8Array {
  const sr = buffer.sampleRate;
  const ch = Math.min(2, buffer.numberOfChannels);
  const channels: Float32Array[] = [];
  for (let c = 0; c < ch; c++) channels.push(buffer.getChannelData(c));

  const startSample = Math.max(0, Math.floor(startSec * sr));
  const endSample = Math.min(buffer.length, Math.ceil(endSec * sr));
  const frames = Math.max(0, endSample - startSample);
  const out = new Uint8Array(frames * ch * 2);
  let o = 0;
  for (let i = 0; i < frames; i++) {
    const idx = startSample + i;
    for (let c = 0; c < ch; c++) {
      // 夹到 [-1,1]（避免溢出削波前的静音跳变）
      let s = channels[c][idx];
      if (s > 1) s = 1;
      else if (s < -1) s = -1;
      const v = Math.round(s < 0 ? s * 32768 : s * 32767);
      out[o++] = v & 0xff;
      out[o++] = (v >> 8) & 0xff;
    }
  }
  return out;
}

/** 在 PCM 字节外加上 RIFF / WAVE(fmt + data) 头，组装成完整 .wav */
export function wrapWav(pcm: Uint8Array, sampleRate: number, channels: number): Uint8Array {
  const dataSize = pcm.byteLength;
  const buf = new ArrayBuffer(44 + dataSize);
  const dv = new DataView(buf);
  const w = (off: number, s: string) => {
    for (let i = 0; i < s.length; i++) dv.setUint8(off + i, s.charCodeAt(i));
  };

  w(0, "RIFF");
  dv.setUint32(4, 36 + dataSize, true);
  w(8, "WAVE");
  w(12, "fmt ");
  dv.setUint32(16, 16, true); // fmt chunk size
  dv.setUint16(20, 1, true); // PCM
  dv.setUint16(22, channels, true);
  dv.setUint32(24, sampleRate, true);
  dv.setUint32(28, sampleRate * channels * 2, true); // byte rate
  dv.setUint16(32, channels * 2, true); // block align
  dv.setUint16(34, 16, true); // bits per sample
  w(36, "data");
  dv.setUint32(40, dataSize, true);
  new Uint8Array(buf, 44).set(pcm);
  return new Uint8Array(buf);
}

/** 把音频切片编码成 data:audio/wav;base64,... */
export function sliceToWavDataUrl(
  buffer: AudioBuffer,
  startSec: number,
  endSec: number
): string {
  const ch = Math.min(2, buffer.numberOfChannels);
  const pcm = encodePcm16(buffer, startSec, endSec);
  const wav = wrapWav(pcm, buffer.sampleRate, ch);
  // 分块转 base64：一次性 apply 太大会爆栈
  let binary = "";
  const CHUNK = 0x8000;
  for (let i = 0; i < wav.length; i += CHUNK) {
    binary += String.fromCharCode(...wav.subarray(i, i + CHUNK));
  }
  return `data:audio/wav;base64,${btoa(binary)}`;
}
