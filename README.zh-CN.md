<div align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="128" height="128" alt="Liner Notes 图标">
  <h1>Liner Notes</h1>
  <p><b>Spotify 正在放的这首歌背后的故事，像深夜电台主持人一样读给你听。</b></p>

  [![Download](https://img.shields.io/github/v/release/AttackOnMorty/liner-notes?label=download&style=flat-square)](https://github.com/AttackOnMorty/liner-notes/releases/latest)
  ![macOS 13+](https://img.shields.io/badge/macOS-13%2B-blue?style=flat-square)
  [![License: MIT](https://img.shields.io/github/license/AttackOnMorty/liner-notes?style=flat-square)](LICENSE)

  [English](README.md) | 简体中文
</div>

https://github.com/user-attachments/assets/ad3e0b70-2b38-42b1-80d1-82feda33566c

<sub>请打开声音。Spotify 开始播放 Mazzy Star 的《Look On Down From The Bridge》，读故事时音乐压低，读完再恢复。</sub>

## 功能

- **歌一开始就讲故事。** 在歌曲开头的几秒里，Liner Notes 会读一段关于这首歌的真实小故事。
- **每句话都有出处。** 故事通过联网搜索整理，只保留有可用来源链接的事实，来源就列在卡片上。
- **音乐自动让位。** 读故事时 Spotify 音量调低，读完再调回来。
- **可以追问。** 对这首歌有问题，直接打字问，会得到简短的回答。
- **中文或英文。** 故事、声音和回答都跟着你选的语言走。

## 安装

```bash
brew install --cask AttackOnMorty/tap/liner-notes
```

也可以从 [Releases](https://github.com/AttackOnMorty/liner-notes/releases/latest) 下载 `.dmg`。App 会自动更新。

## 需要什么

- **macOS 13 或更高版本**，以及 Spotify 桌面版。
- **一个 ChatGPT 账号。** 在 App 里登录，查资料用的是这个账号。
- **一个 Fish Audio API key**，在 [fish.audio](https://fish.audio) 获取，用来朗读故事。费用见 [常见问题](#要花多少钱)。
- **可选：Spotify Premium**，用来提前给播放队列里的歌准备故事。见 [常见问题](#spotify-允许这样用吗)。

## 设置

第一次打开 Liner Notes 时，它会先播放一段示例故事，然后带你完成四步，每一步都会当场检查是否成功。

1. **用 ChatGPT 登录。** 浏览器会打开，看到登录成功的提示后回到 App。
2. **粘贴 Fish Audio API key**，然后点 **Test voice** 试听。
3. **允许访问 Spotify。** Spotify 会打开，在 macOS 弹窗里选 **允许**。Liner Notes 靠这个知道当前在放哪首歌，并调低音量。
4. **连接 Spotify 播放队列**，或者点 **Later**，以后在设置里再连。不连的话，没提前准备过的歌，故事只会显示在卡片上，要点 **Hear** 才会读。

<details>
<summary>如何连接 Spotify 播放队列</summary>

1. 打开 [Spotify 开发者后台](https://developer.spotify.com/dashboard)，新建一个 App。
2. 添加这个 Redirect URI（App 里有复制按钮）：`http://127.0.0.1:47821/oauth/spotify/callback`
3. 勾选 **Web API**，保存，把这个 App 的 Client ID 粘贴到 Liner Notes。
4. Liner Notes 会读一次你的播放队列作为测试。

</details>

## 什么时候会读

- **队列里接下来要放的歌会提前查好。** 这些歌开始播放时，故事会在开头几秒读出来。
- **没提前准备的歌不会出声。** 故事准备好后显示在卡片上，点 **Hear** 收听。
- **暂停在开头的歌，按播放后会读**（前提是它已经有故事）。
- **歌放到后半段不会再读**，找不到可靠来源的歌也不会读。
- **点顶部的喇叭按钮可以关掉自动朗读。** 关掉后故事只显示在卡片上，点 **Hear** 仍然可以收听。
- **故事语言在 设置 → Stories → Language 里改。** 如果 Mac 的首选语言是中文，默认就是中文。

## 隐私

- **发给 OpenAI 的：** 正在查资料的歌曲的歌名、歌手和专辑，以及你的提问和这首歌的故事。
- **发给 Fish Audio 的：** 每段故事的文字，用来转成语音。根据 Fish Audio 的[条款](https://fish.audio/terms)，它可以用这些文字改进模型。
- **发给 Spotify 的：** 读取播放队列的请求，用的是你自己的授权。
- **只留在你 Mac 上的：** 其他所有东西，包括听歌记录、故事、音频和设置，都在 `~/Library/Application Support/Liner Notes`。登录凭证和 key 存在 macOS 钥匙串里。

Liner Notes 没有自己的服务器，也不做任何数据统计。

## 常见问题

### 要花多少钱？

Liner Notes 本身免费，查资料用的是你自己的 ChatGPT 账号。朗读的费用是**每段故事约 0.5 美分**，1000 段大约 4 美元：Fish Audio 的 `s3-pro` 声音按文字量收费，每百万字节 15 美元（[定价](https://docs.fish.audio/developer-guide/models-pricing/pricing-and-rate-limits)，2026 年 12 月），一段故事不论中英文大约 250 字节。每段故事只合成一次，之后保存在你的 Mac 上。

### Spotify 允许这样用吗？

读取当前歌曲和调整音量，用的是你 Mac 上的 Spotify 桌面版。读取播放队列要通过你自己免费创建的 Spotify 开发者 App，而 Spotify 只对 Premium 账号开放这个功能。Spotify 的[开发者政策](https://developer.spotify.com/policy)限制在它的音乐上叠加其他声音，也限制把它的数据发给 AI 模型，而 Liner Notes 处理你的播放队列时两样都会做，所以 Spotify 有可能停用你的开发者 App。即使被停用，除了提前准备故事，其他功能都照常可用。

### 为什么必须联网？

故事要靠联网搜索整理，声音来自 Fish Audio，没有离线语音。

### 为什么某首歌没有读出来？

可能是没有提前准备、歌已经放到后面了，或者找不到有来源支撑的故事。如果卡片上有故事，点 **Hear** 就能听。

### 支持 Apple Music 吗？

不支持，目前只支持 Spotify。

## 从源码构建

需要 Rust（stable）、Node.js 22 和 pnpm（只用于构建界面），以及 Xcode 命令行工具。

```bash
pnpm install
pnpm run tauri:dev      # 开发模式，改代码实时刷新
pnpm run tauri:build    # -> src-tauri/target/release/bundle/macos/Liner Notes.app
pnpm test               # Rust 测试
```

App 是一个 Tauri 窗口：界面是 React（`web/`），其余部分（控制 Spotify、查资料、语音、存储）都是 `src-tauri/core` 里的 Rust 代码。`docs/behaviour-spec.md` 列出了每一条朗读和音量规则，以及覆盖它的测试。

## 许可证

[MIT](LICENSE)。

界面基于 [Looseleaf](https://github.com/kevintngo/looseleaf)：`web/src/components/ui` 里的组件、`web/src/lib/ink` 里的绘图代码和 KevinSans 字体都来自它，遵循它的 MIT 许可证，见 [`web/src/styles/fonts/LICENSE-looseleaf.txt`](web/src/styles/fonts/LICENSE-looseleaf.txt)。
