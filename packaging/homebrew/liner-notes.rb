# Draft cask for a tap repo named homebrew-tap (Casks/liner-notes.rb).
# Update version and sha256 for each release; see docs/RELEASING.md.
cask "liner-notes" do
  version "0.1.0"
  sha256 "TODO: shasum -a 256 of the release dmg"

  url "https://github.com/AttackOnMorty/liner-notes/releases/download/v#{version}/Liner.Notes_#{version}_universal.dmg"
  name "Liner Notes"
  desc "Reads the story behind the song playing in Spotify"
  homepage "https://github.com/AttackOnMorty/liner-notes"

  auto_updates true
  depends_on macos: :ventura

  app "Liner Notes.app"

  zap trash: [
    "~/Library/Application Support/Liner Notes",
    "~/Library/Caches/app.linernotes",
    "~/Library/Preferences/app.linernotes.plist",
    "~/Library/WebKit/app.linernotes",
  ]
end
