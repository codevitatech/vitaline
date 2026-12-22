# Changelog

## 0.3.0

New:

- **AI help for failed jobs** (Settings › Labs, off by default). The log of a
  failed job gets an **Ask AI** button. It builds a prompt from the job's error
  lines, the log tail and, if you want, the changed files and the job's CI
  definition. You always see the prompt first. Known kinds of secrets are masked
  in it, but read it before you share it. Copy it, or hand it to an AI tool
  installed on your computer, which opens in a new window (macOS and Windows).
  Vitaline itself calls no AI service and sends nothing on its own.
- The tray icon is the Vitaline V. It gets a red badge when a pipeline fails.
- On Windows the notch opens and closes with an animated width, and reacts to
  the cursor while another app is in focus.

Fixed:

- Job logs are shown without color codes, section markers and runner timestamps.
- On Windows the notch stays on the primary display when displays or their
  scaling change.
- A very large job log or server answer no longer fills the memory: only the last
  2 MiB of a job log are kept.

Security:

- Your access tokens are no longer sent to another host when a server redirects a
  request. Up to 0.2.1 a redirect could pass a token on. Redirects from https to
  http are refused.
- **If your self-hosted GitLab or GitHub Enterprise address starts with
  `http://` and the server redirects to `https://`**, the project now shows an
  error that asks you to check the address. Change it to `https://` in Settings.
- Each window can use only the commands it needs.

## 0.2.1

- Vitaline is now a CodeVita Solutions project, with a new logo and app icon.
  The logo also replaces the plain "Vitaline" title in the notch, the widget
  and the settings window.
- On Windows, updating from 0.2.0 removes the old version cleanly. Without this,
  the installer stopped with "Unable to uninstall!" because the publisher name
  changed.

Earlier releases are described on the
[releases page](https://github.com/codevitatech/vitaline/releases).
