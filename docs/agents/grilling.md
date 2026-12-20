# Grilling: use AskUserQuestion

This repo overrides the output format of the `grilling` skill (and skills that grill, such as `grill-with-docs`).

Instead of printing the `❓ **Qn**` / `➡️` text blocks, ask each round's questions with the `AskUserQuestion` tool:

- One question per frontier decision; max 4 questions per call. If the frontier has more than 4, split it across consecutive calls within the same round.
- 2-4 options per question. Put your recommended answer first and suffix its label with "(Recommended)"; the user can always pick "Other" for free text.
- Use `multiSelect: true` only when the choices aren't mutually exclusive.

Everything else about grilling stays as is: map the design tree, ask the whole frontier per round, look up facts yourself (sub-agent) instead of asking, and don't act until the user confirms shared understanding.
