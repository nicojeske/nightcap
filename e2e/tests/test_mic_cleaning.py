"""What features/mic_cleaning.py makes of a Track: the synthetic speech at the mic as delivered fails it,
the same with the noise taken down passes."""

import numpy as np

from nightcap_e2e.features import mic_cleaning as mc

SECONDS = 30
RATE = mc.RATE


def judged(track):
    return mc.judge_speech(track)


def track(noise_db: float = mc.NOISE_DB, spoken=None) -> np.ndarray:
    # 7 s in: where the mic's sound stands when a Recording begins isn't known
    return mc.mic_input(SECONDS + 7, noise_db=noise_db, spoken=spoken)[7 * RATE :]


def test_the_mic_as_delivered_has_every_phrase_but_too_much_noise():
    seen = judged(track())
    assert 20 <= seen["snr_db"] <= 28, seen
    assert not seen["missing"], seen
    assert mc.problems(seen)


def test_speech_with_the_noise_taken_down_passes():
    seen = judged(track(noise_db=-70) * 1.5)
    assert seen["snr_db"] >= 38, seen
    assert not mc.problems(seen), seen


def test_digital_silence_at_the_start_hides_no_noise():
    late = np.concatenate([np.zeros(5 * RATE), track()])
    assert judged(late)["snr_db"] <= 28


def test_a_phrase_that_is_missing_is_named():
    seen = judged(track(noise_db=-70, spoken=(0, 2)))
    assert seen["missing"] == ["de"], seen
    assert mc.problems(seen)


def test_a_silent_track_and_a_tone_fail():
    tone = 0.1 * np.sin(2 * np.pi * 440 * np.arange(SECONDS * RATE) / RATE)
    for x in (np.zeros(SECONDS * RATE), tone):
        assert mc.problems(judged(x))


def test_a_track_far_shorter_than_the_recording_fails():
    assert mc.problems(judged(track(noise_db=-70)[: 10 * RATE]))
