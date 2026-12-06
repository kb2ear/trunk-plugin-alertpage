# Changelog

## [0.1.0]

- First release: uploads each recorded call to AlertPage's `file.php` as its Trunk Recorder
  `upload.sh` did: the M4A (the WAV when the recorder has no M4A encoder) and the call's JSON as
  `userfile[]`, named `<call>.m4a` and `<call>.json`, with `apikey`, `system` and `filename_only`.
- Each system has its AlertPage system name and API key; a site of a multi-site system can have its
  own (each site was a system with its own `upload.sh` line in Trunk Recorder). A system can use
  another upload address.
- Talkgroup filter per system. Calls with no audio are skipped.
- A wrong key fails at once; AlertPage's own trouble ("Could not open the system file.") and a
  server that's down are retried (after 10 s, 1 min, 5 min and 15 min), and calls waiting at
  shutdown are kept for the next start.
