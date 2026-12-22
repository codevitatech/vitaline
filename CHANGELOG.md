# Changelog

## 0.3.1

Fixed:

- An open job log stays open when a refresh fails or a newer pipeline arrives.
  **Ask AI** works only for the latest pipeline, so it is then disabled and the
  log says why.
- On macOS, autocorrect no longer changes what you type in the address, project,
  branch and AI tool fields of the settings (`main` became `Main`, and the
  pipeline was not found).
- On macOS the hidden notch no longer reacts to the cursor in the background.

Security:

- API keys typed into the AI tool command are masked in the command that the
  prompt preview shows. Keys on their own, or inside a script or a URL, can
  still be visible.
- More rare forms of secrets are masked in the AI prompt. Still read it before
  you share it.
- Rust packages with known security advisories are updated.
- Each window gets only the permissions and settings it uses.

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
