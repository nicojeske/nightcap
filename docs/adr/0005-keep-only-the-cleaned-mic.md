# Keep only the cleaned mic, with a share of the raw one in it

Nightcap cleans the user's microphone while it records, and the Mic track and the Mix hold only the result: there is **no raw Track beside it**. The noise removal is RNNoise with **the raw mic mixed back in 18 dB down**, followed by WebRTC's automatic gain (AGC2). We chose it by ear, in blind comparisons on one headset. Plain RNNoise removes keyboard and mouse clicks better, but it swallows pieces of shouts and laughs, down to digital silence, and what cleaning removes is lost for good. SteamReplay finds laughter and makes transcripts from the Mic track, so the voice matters more than perfect silence. That is why faint clicks and a little room noise stay audible: it is the price of the raw share, not a bug.

One switch, on by default, turns noise removal and gain off together. The Mic track then holds the mic as the device delivers it.

## Considered Options

- **Keep the raw mic as an extra Track**: nothing would be lost, but the format's streams would change for every reader, for a Track nobody listens to.
- **Plain RNNoise**: best at clicks, worst at shouts and laughs.
- **DeepFilterNet3**: between the two by ear, at a higher cost, with a much larger model and no release since 2023.
- **WebRTC's own noise suppression**: cheap, but clicks stay.
- **Bring the raw mic back only where something loud disappears**: as good as plain RNNoise on clicks, uneven on shouts, and code of our own to tune.

## Consequences

- A Recording made with cleaning on can't be made raw again, nor cleaned better later.
- The cleaned mic is mono, the same on both sides.
- Mics that other software has cleaned already are cleaned twice. That hardly changes speech but can take more off loud laughter. There is no detection; the switch is for that.
