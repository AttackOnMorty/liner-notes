# Releasing

Releases are built on GitHub Actions (`.github/workflows/release.yml`) when you push a tag like `v0.1.0`. The workflow runs the tests, builds a universal app, signs and notarizes it, and uploads a **draft** release with the `.dmg` and the updater files. Nothing is published until you publish the draft.

## One-time setup

### 1. Replace the placeholders

- `TODO-OWNER` in `src-tauri/tauri.conf.json` (updater endpoint), `packaging/homebrew/liner-notes.rb` and the README's Homebrew line: your GitHub user or organisation.
- The copyright holder in `LICENSE`.

### 2. Make the updater key

The app checks `latest.json` on GitHub at launch and installs newer releases for the next start. Updates must be signed with your own key:

```bash
pnpm tauri signer generate -w ~/.tauri/liner-notes.key
```

- Paste the contents of `~/.tauri/liner-notes.key.pub` into `plugins.updater.pubkey` in `src-tauri/tauri.conf.json` and commit it.
- Keep the private key safe. If you lose it, existing installs can no longer update.

### 3. Add the repository secrets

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

### 4. Create the Homebrew tap

Create a public repo named `homebrew-tap` and copy `packaging/homebrew/liner-notes.rb` to `Casks/liner-notes.rb` in it. Users then install with `brew install --cask <owner>/tap/liner-notes`.

## Each release

1. Bump the version in `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `package.json`, then commit.
2. Tag and push: `git tag v0.2.0 && git push origin v0.2.0`.
3. When the workflow finishes, open the draft release, check the notes, download the `.dmg` and open it once on your Mac, then **Publish**. The updater only sees published releases.
4. Update the cask in the tap: set `version`, and `sha256` to the output of `shasum -a 256 "Liner.Notes_<version>_universal.dmg"`.
