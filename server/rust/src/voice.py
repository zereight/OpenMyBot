import io
import json
import os
import select
import signal
import struct
import sys
import traceback
import wave

IDLE_SECONDS = 120
SENTENCE_SECONDS = 60
PAUSE_SECONDS = 0.45

answers = os.fdopen(os.dup(1), "wb")
os.dup2(2, 1)

import numpy as np
from supertonic import TTS

tts = TTS(auto_download=False, intra_op_num_threads=2)
style = tts.get_voice_style("F1")


def spoken(text, language):
    _, unknown = tts.model.text_processor.validate_text(text)
    for character in unknown:
        text = text.replace(character, " ")
    sound, _ = tts.synthesize(
        text,
        style,
        lang=language.split("-")[0],
        total_steps=12,
        speed=1.05,
        silence_duration=PAUSE_SECONDS,
    )
    pause = np.zeros(int(PAUSE_SECONDS * tts.sample_rate))
    samples = np.concatenate([sound.squeeze(), pause])
    kept = io.BytesIO()
    with wave.open(kept, "wb") as clip:
        clip.setnchannels(1)
        clip.setsampwidth(2)
        clip.setframerate(tts.sample_rate)
        clip.writeframes((np.clip(samples, -1, 1) * 32767).astype("<i2").tobytes())
    return kept.getvalue()


while select.select([sys.stdin], [], [], IDLE_SECONDS)[0]:
    line = sys.stdin.buffer.readline()
    if not line:
        break
    signal.alarm(SENTENCE_SECONDS)
    try:
        clip = spoken(**json.loads(line))
    except Exception:
        traceback.print_exc()
        clip = b""
    signal.alarm(0)
    answers.write(struct.pack(">I", len(clip)) + clip)
    answers.flush()
