// マイクの音声を 16kHz・モノラル・s16le に変換して、約100ms ごとにメインスレッドへ渡す。
const TARGET_RATE = 16000;
const CHUNK = 1600; // 100ms

class KoeCaptureProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    // sampleRate は AudioWorkletGlobalScope の値（入力のサンプリングレート）
    this.ratio = sampleRate / TARGET_RATE;
    this.pos = 0;
    this.acc = 0;
    this.count = 0;
    this.out = new Int16Array(CHUNK);
    this.outLen = 0;
    this.sumSq = 0;
  }

  process(inputs) {
    const input = inputs[0];
    if (!input || input.length === 0) return true;
    const ch = input[0];
    for (let i = 0; i < ch.length; i++) {
      // 複数チャンネルなら平均してモノラルにする
      let x = ch[i];
      if (input.length > 1) {
        for (let c = 1; c < input.length; c++) x += input[c][i];
        x /= input.length;
      }
      // 区間平均で間引く（簡易的な低域通過フィルタを兼ねる）
      this.acc += x;
      this.count++;
      this.pos += 1;
      if (this.pos >= this.ratio) {
        this.pos -= this.ratio;
        const y = Math.max(-1, Math.min(1, this.acc / this.count));
        this.acc = 0;
        this.count = 0;
        this.sumSq += y * y;
        this.out[this.outLen++] = y < 0 ? y * 32768 : y * 32767;
        if (this.outLen === CHUNK) {
          const rms = Math.sqrt(this.sumSq / CHUNK);
          const buf = this.out.slice().buffer;
          this.port.postMessage({ pcm: buf, rms }, [buf]);
          this.outLen = 0;
          this.sumSq = 0;
        }
      }
    }
    return true;
  }
}

registerProcessor("koe-capture", KoeCaptureProcessor);
