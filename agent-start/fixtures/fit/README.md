# Fixtures of "Check fit"

- `basalt_plan_docs.json`: **from Basalt's documentation, not from a real run.** The `memory` section is the example
  in `docs/configuration/gpus.md` of Basalt 0.10.0 (c75d63a71); the fields around it are filled in from the same page.
  Replace it with the output of a real `--gpu-plan` run once the owner has approved one.
- `basalt_start_nano.log`: a real start of Mistral 5 Nano with Basalt 0.10.0 (2026-12-20), trimmed: no paths, no
  request lines.
- `basalt_start_nano_replies.log`: another real start of it (2026-12-21), trimmed: the load and its first four replies.
- `ncx_ultra.log`, `ncx_ultra_tuned.log`: two real starts of NemoChonk Ultra with Strata 0.1.85 (2026-12-21),
  trimmed: the memory lines only, no paths.
- `strata_rules.json`: what Strata Control's own planning rules answer (the version is in it), recorded by
  `agent-start\xtask\strata_rules.py`. Never edited by hand.
