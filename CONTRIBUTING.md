# Contributing to AriaNX

Bug reports, successful compatibility tests, documentation fixes and code changes are all welcome. You can help without building the app.

## Report a bug or compatibility result

Search [existing issues](https://github.com/9SpeedRoll/AriaNX/issues) first. Add your findings to a matching report or [open a new issue](https://github.com/9SpeedRoll/AriaNX/issues/new).

1. Give your AriaNX version, Switch model, handheld or docked mode, and PC host software and version.
2. Describe what you tried, what you expected and what happened. Include the shortest steps that reproduce a problem and how often it happens.
3. For streaming issues, include the resolution, frame rate, codec, bitrate, pacing profile and connection type. For remote play, mention whether you used a built-in connection or an external sysmodule.
4. Attach a relevant screenshot, benchmark or short log if you have one. Remove pairing PINs, keys, account details, private addresses and device names before posting.

For a compatibility report, tell us whether pairing worked, whether a stream started and how video, audio and controls behaved. Reports for built-in NetBird and WireGuard are especially useful.

## Submit a change

1. Read the [Switch build instructions](README.md#build-the-rust-client). Create a branch from the latest `main` and keep each pull request focused on one change.
2. Run the [local checks](README.md#run-local-checks) relevant to your change. Add a regression test for a bug fix where practical.
3. For timing changes, compare average and p99 delay and frame intervals under the same settings. Label simulations and Switch measurements separately.
4. Open a pull request against this repository’s `main`. Explain what changed, how you tested it and what remains untested. Include before-and-after screenshots for visible changes.
