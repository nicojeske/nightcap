# Nightcap

Records games in the background in place of Steam recording, keeping the most recent footage with each audio source on its own track, so SteamReplay can find the good moments in it.

Library and Enrichment terms (Clip, Clip Context, Enrichment, Transcript, Gaming night, ...) are Fireshare's (`~/projects/fireshare/GLOSSARY.md`). Moment and Highlight are SteamReplay's; Nightcap's **Recording** means the same as SteamReplay's (`~/projects/steamreplay/GLOSSARY.md`).

## Language

**Steam recording**:
Steam's own background recording (Steam Game Recording), which Nightcap replaces.
_Avoid_: Steam Game Recording (in running text), GameDVR

**Game**:
A program launched through Steam, a store game or a non-Steam shortcut, known by its appid. Nightcap records only games.
_Avoid_: App, title, program

**Game window**:
The window of a **Game** whose picture Nightcap records: the largest of the Game's windows that is showing the game's frames. When it closes, or a larger one starts showing frames (a launcher, then the game), a new **Recording** begins. A minimized Game window is still the Game window.
_Avoid_: Frame source, capture target

**Skipped game**:
A **Game** the user told Nightcap never to record.
_Avoid_: Blacklisted game, excluded game, ignored game

**Buffer**:
The footage Nightcap keeps on disk, one for all **Games** on the PC: the most recent footage, up to a set length of footage and a set size, with the oldest deleted first. It also keeps some space free on its disk, deleting the oldest footage sooner when the disk fills up. Apart from that, footage leaves the Buffer only when newer footage pushes it out, never because it is old.
_Avoid_: Replay buffer, ring buffer, cache

**Recording**:
The footage of one run of a **Game**, from the first frame of its **Game window** to its stop, kept together in the **Buffer**; if recording has to restart (after sleep, for example) or the Game window changes, a new one begins. Only one Recording runs at a time: when a newer Game starts, it takes over. SteamReplay reads it as one of its Recordings.
_Avoid_: Session, video, clip

**Track**:
One audio stream of the footage holding one sound source: the **Game track**, **Mic track**, **Voice track**, **Other track**, or the **Mix**.
_Avoid_: Channel, stream (in user-facing text)

**Game track**:
The **Track** with the sound of the **Game** being recorded.
_Avoid_: Game audio

**Mic track**:
The **Track** with the user's own microphone, by default cleaned: noise and clicks reduced, the volume evened out.
_Avoid_: Voice (that is the **Voice track**)

**Voice track**:
The **Track** with the voice-chat apps, such as Discord: the friends' voices.
_Avoid_: Chat track, Discord track

**Other track**:
The **Track** with every other sound on the PC: music, browser, notifications.
_Avoid_: Desktop audio, system audio

**Mix**:
The **Track** that holds all the other tracks mixed together, for tools that read a single track.
_Avoid_: Master, combined track

**Marker**:
A point in a **Recording** kept with its footage, set when the user presses the **Marker hotkey** or when an achievement unlocks in the **Game**. A pressed Marker sits at the moment of the press; an achievement Marker sits at the moment of the unlock.
_Avoid_: Bookmark, event

**Marker hotkey**:
The key the user presses to set a **Marker** in the **Recording** running at that moment. Taken over from Steam's own marker key when Nightcap is first set up.
_Avoid_: Bookmark key, clip key
