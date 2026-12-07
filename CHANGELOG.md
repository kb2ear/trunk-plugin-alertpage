# Changelog

## [0.1.0]

- First release: uploads each recorded call to AlertPage as its Trunk Recorder upload script did:
  the M4A (the WAV when the recorder has no M4A encoder) and the call's JSON.
- One API key for the plugin, which a system can replace with its own, and a site of a multi-site
  system with its own again. Each system has its AlertPage system name (`ex-nj-…`); a site can
  have its own.
- The upload address is fixed: no setting shows or changes it, and nothing the card or log shows
  repeats the server's address or its replies.
- Talkgroup filter per system. Calls with no audio are skipped.
- A refused key fails at once; AlertPage's own trouble and a server that's down are retried (after
  10 s, 1 min, 5 min and 15 min), and calls waiting at shutdown are kept for the next start.
