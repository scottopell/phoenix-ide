# phoenix-browser stops reaching story readiness after about 75 page loads

`ui/scripts/capture-annotations.mjs` run in one phoenix-browser session stopped
reaching its readiness marker around the 75th Ladle story load (two of two runs
of 90). An independent reviewer reproduced it on the base commit and on stories
with no annotations. Plain Playwright loading the same stories does not stall,
which points at phoenix-browser or its CDP use. Root cause unknown.

The script works around it by restarting the browser per theme and layout.

## Done when
- The root cause is identified, or ruled out of phoenix-browser with evidence.
- 100+ story loads complete in one session, and the per-group restart is removed.
