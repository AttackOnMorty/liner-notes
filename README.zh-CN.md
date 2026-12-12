<div align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="128" height="128" alt="Liner Notes 图标">
  <h1>Liner Notes</h1>
  <p><b>给 Spotify 配一位深夜电台主持人，讲你听的歌背后的故事。</b></p>

  [![Download](https://img.shields.io/github/v/release/AttackOnMorty/liner-notes?label=download&style=flat-square)](https://github.com/AttackOnMorty/liner-notes/releases/latest)
  ![macOS 13+](https://img.shields.io/badge/macOS-13%2B-blue?style=flat-square)
  [![License: MIT](https://img.shields.io/github/license/AttackOnMorty/liner-notes?style=flat-square)](LICENSE)

  [English](README.md) | 简体中文
</div>

https://github.com/user-attachments/assets/6c92b8d1-49a2-4a16-ad62-7cf1ba34c727

<sub>请打开声音。Spotify 开始播放 Mazzy Star 的《Look On Down From The Bridge》，读故事时音乐压低，读完再恢复。</sub>

## 功能

- **歌一开始就讲故事。** 在歌曲开头的几秒里，Liner Notes 会读一段关于这首歌的真实小故事。Spotify 接下来要放的两首歌会提前准备好；如果你跳到别的歌，故事会显示在卡片上，点 **Hear** 收听。
- **每句话都有出处。** 故事通过联网搜索整理，只保留有可用来源链接的事实，来源就列在卡片上。
- **音乐自动让位。** 读故事时 Spotify 音量调低，读完再调回来。
- **可以追问。** 对这首歌有问题，直接打字问，会得到简短的回答。
- **中文或英文。** 故事、声音和回答都跟着你选的语言走。

## 需要什么

- **macOS 13 或更高版本**，以及 Spotify 桌面版。目前只支持 Spotify。
- **一个 ChatGPT 账号。** 在 App 里登录，查资料用的是这个账号。
- **一个 Fish Audio API key**，在 [fish.audio](https://fish.audio) 获取，用来朗读故事，免费账号就够。见 [常见问题](#要花多少钱)。
- **可选：Spotify Premium**，用来提前给接下来要放的歌准备故事。见 [常见问题](#spotify-允许这样用吗)。

## 安装

```bash
brew install --cask AttackOnMorty/tap/liner-notes
```

也可以从 [Releases](https://github.com/AttackOnMorty/liner-notes/releases/latest) 下载 `.dmg`。App 会自动更新。

## 设置

第一次打开 Liner Notes 时，它会先播放一段示例故事，然后带你完成四步，每一步都会当场检查：用 ChatGPT 登录、粘贴 Fish Audio key、允许访问 Spotify、连接 Spotify 播放队列（这一步可以跳过）。

<details>
<summary>如何连接 Spotify 播放队列</summary>

1. 打开 [Spotify 开发者后台](https://developer.spotify.com/dashboard)，新建一个 App。
2. 添加这个 Redirect URI（App 里有复制按钮）：`http://127.0.0.1:47821/oauth/spotify/callback`
3. 勾选 **Web API**，保存，把这个 App 的 Client ID 粘贴到 Liner Notes。
4. Liner Notes 会读一次你的播放队列作为测试。

</details>

## 隐私

- **发给 OpenAI 的：** 正在查资料的歌曲的歌名、歌手和专辑，以及你的提问和这首歌的故事。
- **发给 Fish Audio 的：** 每段故事的文字，用来转成语音。根据 Fish Audio 的[条款](https://fish.audio/terms)，它可以用这些文字改进模型。
- **发给 Spotify 的：** 读取播放队列的请求，用的是你自己的授权。
- **只留在你 Mac 上的：** 其他所有东西，包括听歌记录、故事、音频和设置，都在 `~/Library/Application Support/Liner Notes`。登录凭证和 key 存在 macOS 钥匙串里。

Liner Notes 没有自己的服务器，也不做任何数据统计。

## 常见问题

### 要花多少钱？

通常不花钱。Liner Notes 本身免费，查资料用的是你自己的 ChatGPT 账号，朗读用的是 Fish Audio 的免费模型 `s3-pro-free`，账户没有余额也能用。Fish Audio 说它"在合理使用范围内"免费，但没公布具体额度（[定价](https://docs.fish.audio/developer-guide/models-pricing/pricing-and-rate-limits)，2026 年 12 月）。如果免费模型拒绝了某段故事，Liner Notes 会改用付费的 `s3-pro` 合成：**每段约 0.5 美分**，1000 段大约 4 美元，从你的 Fish Audio 余额扣。每段故事只合成一次，之后保存在你的 Mac 上。

### Spotify 允许这样用吗？

读取当前歌曲和调整音量，用的是你 Mac 上的 Spotify 桌面版。读取播放队列要通过你自己免费创建的 Spotify 开发者 App，而 Spotify 只对 Premium 账号开放这个功能。Spotify 的[开发者政策](https://developer.spotify.com/policy)限制在它的音乐上叠加其他声音，也限制把它的数据发给 AI 模型，而 Liner Notes 处理你的播放队列时两样都会做，所以 Spotify 有可能停用你的开发者 App。即使被停用，除了提前准备故事，其他功能都照常可用。

### 为什么某首歌没有读出来？

可能是没有提前准备、歌已经放到后面了，或者找不到有来源支撑的故事。如果卡片上有故事，点 **Hear** 就能听。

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
