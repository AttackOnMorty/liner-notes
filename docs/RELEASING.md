# Releasing

Releases are built on GitHub Actions (`.github/workflows/release.yml`) when you run it from main. The workflow runs the tests, builds a universal app, signs and notarizes it, and uploads a **draft** release with the `.dmg` and the updater files. Nothing is published until you publish the draft.

## One-time setup

### 1. The updater key

The app checks `latest.json` on GitHub at launch and installs newer releases for the next start. Updates are signed with the key whose public half is `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`. The private key is `~/.tauri/liner-notes.key` on the maintainer's Mac. Keep it safe: if it is lost, existing installs can no longer update.

To start over with a new key (existing installs will then stop updating):

```bash
pnpm tauri signer generate -w ~/.tauri/liner-notes.key
```

and paste `~/.tauri/liner-notes.key.pub` into `plugins.updater.pubkey`.

### 2. Add the repository secrets

GitHub → the repo → Settings → Secrets and variables → Actions → New repository secret.

| Secret | What it is |
| --- | --- |
| `APPLE_CERTIFICATE` | Your **Developer ID Application** certificate exported from Keychain Access as a `.p12`, then base64-encoded: `base64 -i cert.p12 \| pbcopy` |
| `APPLE_CERTIFICATE_PASSWORD` | The password you set when exporting the `.p12` |
| `APPLE_SIGNING_IDENTITY` | The certificate's name, e.g. `Developer ID Application: Your Name (TEAMID)` (`security find-identity -v -p codesigning`) |
| `APPLE_ID` | The Apple ID email of your developer account |
| `APPLE_PASSWORD` | An app-specific password for that Apple ID (appleid.apple.com → Sign-In and Security → App-Specific Passwords) |
| `APPLE_TEAM_ID` | Your 10-character team ID (developer.apple.com → Membership) |
| `TAURI_SIGNING_PRIVATE_KEY` | The contents of `~/.tauri/liner-notes.key` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | The password you gave `tauri signer generate` (empty if none) |

### 3. Create the Homebrew tap

Create a public repo named `homebrew-tap` and copy `packaging/homebrew/liner-notes.rb` to `Casks/liner-notes.rb` in it. Users then install with `brew install --cask AttackOnMorty/tap/liner-notes`; add that line to the README's Install section.

## Each release

1. Bump the version in `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml`, `src-tauri/core/Cargo.toml` and `package.json`, then commit and push to main.
2. Run the workflow: `gh workflow run release.yml` (or Actions → Release → Run workflow).
3. When the workflow finishes, open the draft release, check the notes, download the `.dmg` and open it once on your Mac, then **Publish**. Publishing creates the tag `v<version>` on the commit it built. The updater only sees published releases.
4. Update the cask in the tap: set `version`, and `sha256` to the output of `shasum -a 256 "Liner.Notes_<version>_universal.dmg"`.
