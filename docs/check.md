# Book check (`nifelheim check`)

`nifelheim check` measures a book against a **check profile**: a data file of thresholds, each with its provenance. It is pure arithmetic over the ONML document and the rendered audio; no model runs in the rule engine. Reports carry rule ids, scopes and numbers, never manuscript text.

```sh
nifelheim check book --project <ID> --onml book.onml          # ONML rules + audio rules
nifelheim check book --project <ID> --onml book.onml --asr    # + every segment against its text
nifelheim check onml book.onml                                # ONML rules only, no project
nifelheim check audio chapter.wav                             # audio rules on one file, as it is
nifelheim check release --project <ID> --onml book.onml --key 'A-01@chapter:c1' --reason '...'
nifelheim check releases --project <ID>
```

Exit code 3 if a finding of severity `error` is not released. `--json` prints the report (`nifelheim-check-report`, version 1).

## What is checked

| Rule | Checks | Where | Default limit (reading) | Severity |
| --- | --- | --- | --- | --- |
| `O-01` | Narrator `say` with more than 2 sentences or 35 words under one direction | ONML | 2 / 35 | hint |
| `O-02` | Planned pauses of 700 ms or more per estimated minute (125 words/min) | ONML | warn below 4 | warning |
| `O-03` | Scene change without a pause of 900 ms or more | ONML | 900 ms | warning |
| `O-04` | More than 80 % of the says of a scene share one style and intensity | ONML | 0.8 | hint |
| `O-05` | All pauses of a scene equally long (3 or more) | ONML | 3 | hint |
| `A-01` | Pauses of 700 ms or more per minute | audio, per chapter | warn below 4, **error below 2** | error / warning |
| `A-02` | Pauses of 400 ms or more per minute | audio, per chapter | warn below 8 | warning |
| `A-03` | Variation (std/mean) of pauses of 400 ms or more | audio, per chapter | warn below 0.30 | warning |
| `A-04` | Share of pauses of 1000 ms or more among all pauses | audio, per chapter | warn below 0.05 | warning |
| `A-05` | Variation of the syllable rate between phrases | audio, per chapter | warn below 0.10 | warning |
| `A-06` | Median syllable rate (energy approximation) | audio, per chapter | 5.6 to 6.4 per s, margin 10 % | warning |
| `B-01` | Loudness range (EBU R128 LRA) | audio, per chapter | warn below 3.0 LU | warning |
| `B-02` | Level spread between phrases (loudest minus quietest tenth) | audio, per chapter | warn below 3.5 dB | warning |
| `B-03` | Integrated loudness and true peak of the book as it will be mastered | audio, book | -18.9 LUFS ± 0.5, -1.0 dBTP | warning |
| `R-01` | Melody: pitch range p90 to p10 over all sentences of a role | audio, per role | warn below 9 semitones | warning |
| `R-02` | Staccato suspicion: lowest nPVI and highest syllable contrast in the ensemble | audio, per role | needs 2 roles with 3 segments each | hint |
| `R-03` | Pace of a role: words per minute of speaking time | audio, per role | 120 to 132 | warning |
| `Q-01` to `Q-03` | Transcript against target text: omission, repetition, word error rate | `--asr` | `AsrLimits` | error |

Not implemented: `E-01` and `E-02` (distance between voices). A fixed normalisation of the timbre distance needs ensemble audio with a known verdict to be calibrated against; the reports list both as skipped (`not_implemented`). A skipped rule is never a passed rule: a chapter shorter than `measure.min_scope_seconds` (180 s) is too short for the statistics and is listed as skipped, a role with too little speech likewise.

Measurements follow the speaking-profile script the limits were measured with: 16 kHz mono, 10 ms frames, silence 35 dB below the 95th percentile of the frame level, syllable nuclei from the 2 to 8 Hz level envelope. `R-01` follows the role comparison of the Fernflure test (32 ms frames, autocorrelation, louder 60 % of the frames). Values are comparable only with this method. `B-01` uses the `ebur128` crate, which agrees with ffmpeg to a few percent.

## The profile file

One JSON file, `nifelheim-check-profile` version 1. The default ships inside the program ([`crates/nifelheim-quality/profiles/check-default.json`](../crates/nifelheim-quality/profiles/check-default.json)).

```json
{
  "format": "nifelheim-check-profile",
  "version": 1,
  "name": "default",
  "narrator_roles": ["narrator", "erzaehler"],
  "measure": { "min_scope_seconds": 180 },
  "rules": {
    "A-01": { "source": "measured", "reference": "4 spoken readings", "warn": 4.0, "error": 2.0,
              "params": { "min_pause_ms": 700 } }
  },
  "genres": {
    "reading": { "rules": {} },
    "drama":   { "rules": { "A-01": { "source": "guess", "warn": 3.0, "error": 1.5 } } }
  }
}
```

- `source` is the provenance of the values of a rule: `measured` (on reference material), `experience` (learned in a production and confirmed by listening) or `guess` (provisional). Only the reading values are measured so far; the `drama` section is a guess.
- `warn` and `error` are limits that a value must not fall below. Only a rule with an `error` limit can block the export. Rules without limits (`A-06`, `B-03`, `R-02`, `R-03`, `O-01` and `O-03` to `O-05`) have a fixed `severity` (`hint`, `warning` or `error`) that a file may change. `enabled: false` switches a rule off.
- `params` are numbers named by the rule (`min_pause_ms`, `max_words`, `min_wpm`, ...). Unknown fields, rules, parameters and genres are refused; so is a newer `version`.
- `narrator_roles` are the role ids that count as narrator for `O-01` in an ensemble. In a single narrator reading every role narrates.

**Genre.** `reading` (one narrator) applies for a casting in `single_narrator` mode, `drama` (ensemble) for `ensemble`; `--genre` overrides. A genre section replaces single values of the common rules.

**Overriding.** `<project>/check-profile.json` and `--profile FILE` are overlays of the same schema in which every field is optional. They are applied in this order: shipped common rules, shipped genre section, then for each overlay its common rules and its genre section. A later layer wins; values it does not name stay. `check book` reports the layers (`default`, `project`, `file`). The export reads the project file and `--check-profile FILE`.

## Export gate and release

`audiobook export` runs the check (without the transcript comparison) before anything is written:

- findings of severity `error` stop it with `check_blocked` and the list of keys (`<rule>@<scope>`); warnings and hints never do;
- a person releases single findings: `nifelheim check release --key A-01@chapter:c1 --reason "..."`. An agent is refused (`release_requires_human`). The release is stored in `<project>/check-releases.json` and holds only for the current state of the book (speech and montage); a change of text, voice or montage voids it;
- `--override-reason` covers open check errors like open blockers and is logged with them (`overridden_checks` in `export-report.json`).

Findings of the transcript comparison (`Q-xx`) are part of `check book --asr` only; the export does not run a recognizer. Faulty segments are blocked by the segment gate as before.

## Transcript comparison

With `--asr` (or `--asr-model FILE`) each stored segment is recognized and compared with its target text (`compare_text`). Without `--asr-model` the installed default whisper.cpp model is used, as for `render --quality-check`. If none is installed the report says `transcript: skipped` with the reason; it never reads as passed. A segment the recognizer cannot process is listed under `skipped` (`asr_failed`).

German number words and digits count as the same word when texts are compared: 0 to 9999 as one word (including compounds such as "dreiundzwanzig", "zweitausenddreihundert", "neunzehnhundertachtzig"), "acht Uhr zwölf" and "8.12" or "8:12", thousands dots ("1.200"), leading zeros. Not covered: decimals, ordinals, numbers above 9999 and number words split into several words. The article "ein" stays a word.
