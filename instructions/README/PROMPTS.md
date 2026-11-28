# PROMPTS — Copy/paste prompts for the human

> Use these in your AI IDE (Antigravity, Cursor, Claude Code, etc.).

## 1. The one-liner (default)
```text
Refer to the README folder and build Kodai.
```
(The AI should open `README/00_START_HERE.md` and follow it. If your IDE doesn't auto-discover it, use prompt 2.)

## 2. Explicit kickoff
```text
Open README/00_START_HERE.md and follow it exactly. Build Kodai milestone by milestone in AUTONOMOUS-BUILD mode.
Update README/PROGRESS.md and README/DECISIONS.md as you go. Stop only for the situations listed in section 4.3.
```

## 3. Step-by-step mode
```text
Refer to the README folder and build Kodai in STEP-BY-STEP mode. Do milestone M00 only, then stop and report.
```

## 4. Single milestone
```text
Refer to the README folder. Build ONLY milestone M05 (README/milestones/M05_ram_governor_and_hibernate.md). Then stop and report.
```

## 5. Resume after a break
```text
Refer to the README folder. Read README/00_START_HERE.md and README/PROGRESS.md, summarize where we are in 5 lines,
then continue with the first milestone not marked DONE.
```

## 6. Review / audit current code against the spec
```text
Audit the repository against README/. For each milestone marked DONE: verify its Definition of Done, list unmet items,
and check the Motto (low RAM, cross-platform, any GPU) and safety rules. Do not change code; produce a report as docs/AUDIT.md.
```

## 7. Fix a failing CI job
```text
CI is failing on <OS>: <paste log>. Follow README/21_ai_builder_rules.md. Find the root cause, fix it without weakening
safety defaults or skipping tests, add a regression test, and update PROGRESS.md.
```

## 8. Memory regression
```text
The memory regression test (README/milestones/M05...) reports idle RSS <X> MB and active <Y> MB. Profile and reduce.
Explain each change and its measured effect. Do not remove features without asking.
```

## 9. Add a new "Original" feature
```text
I want to add a new Original feature: <describe>. Following README/03_kodai_originals_K1-K20.md format, write the spec
(Problem/Design/Notes/Acceptance), add a blueprint to README/03c_..., an ADR in DECISIONS.md, and a PROGRESS.md row.
Do not implement until I confirm. State RAM cost, cross-platform behavior, and which motto pillar it serves.
```

## 10. Hardware test helper
```text
Generate a step-by-step manual test for <GPU/OS> from README/docs/MANUAL_TESTS.md, with exact commands, expected output,
and a results template. Then, after I paste results, update README/docs/GPU_BACKEND_MATRIX.md and PROGRESS.md.
```

## 11. Security review pass
```text
Do a security review of <crate/module> against README/docs/THREAT_MODEL.md and README/10_safety_security.md.
List findings by severity with reproduction tests. Fix high-severity items. Do not weaken defaults.
```

## 12. Release prep
```text
Prepare release <version>: follow README/milestones/M12_polish_and_1_0.md checklist, update CHANGELOG.md, verify CI,
signing, SBOM, docs, and list anything not ready.
```

## Tips for the human
- Let the AI finish a milestone before you intervene; read `PROGRESS.md` to see status.
- If the AI says "NEEDS HUMAN TEST", run the matching procedure in `docs/MANUAL_TESTS.md` and paste results back.
- If the AI proposes a new dependency, check: license (MIT/Apache-2.0/BSD), maintenance, size impact.
- Commit often. Tag after each milestone (`m00`, `m01`, …) so you can roll back.
