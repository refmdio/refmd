//! Localized EN/JA tutorial document copy for new accounts.

pub(super) struct StarterDoc {
    pub(super) title: &'static str,
    pub(super) body: &'static str,
}

pub(super) const JA_WELCOME: StarterDoc = StarterDoc {
    title: "ようこそ RefMD へ",
    body: r#"---
tags:
  - tutorial
---

# ようこそ RefMD へ

RefMD は、**エンドツーエンド暗号化（E2EE）**と**リアルタイム共同編集**を備えた Markdown ワークスペースです。

> [!tip] はじめに
> このノートは通常のドキュメントです。自由に書き換えて試したり、不要になったら削除したりできます。

## クイックスタート

チェックボックスをクリックして、基本操作を試してみましょう：

- [ ] この行をクリックして **ライブプレビュー** での編集を試す
- [ ] 右上のモード切替や `Ctrl/Cmd + E` で **ライブプレビュー / ソース / 分割 / 閲覧** を切り替える
- [ ] `Ctrl/Cmd + K`（または `Ctrl/Cmd + P`）で **コマンドパレット** を開く
- [ ] [[Markdown 記法ガイド]] を開いて、テーブル・数式・Mermaid・コールアウトなどを試す

## ノート同士をつなぐ

`[[` と入力するとワークスペース内のノートを補完してリンクできます：

- 記法の一覧を見る → [[Markdown 記法ガイド]]
- 特定の見出しへジャンプ → [[Markdown 記法ガイド#テーブル]]

### ノート埋め込みのプレビュー

`![[ノート名#見出し]]` と書くと、別ノートの内容をそのまま埋め込んで表示できます：

![[Markdown 記法ガイド#ノート埋め込みのサンプル]]

## RefMD の主な機能

- **複数デバイス同期 & E2EE**: すべてのノートは端末上で暗号化され、同期先サーバでも本文は読めません。
- **共有とコメント**: メンバー招待やリンク共有、選択テキストへのコメントスレッドに対応しています。
- **プラグイン**: 設定のプラグイン画面から Mermaid 図・数式レンダラや各種拡張を有効にできます。
"#,
};

pub(super) const JA_GUIDE: StarterDoc = StarterDoc {
    title: "Markdown 記法ガイド",
    body: r#"---
tags:
  - tutorial
  - markdown
author: RefMD
---

# Markdown 記法ガイド

このノートでは RefMD で使える Markdown 記法をまとめています。各ブロックをクリックすると、その場で編集しながら挙動を確認できます。

## テキスト装飾

- **太字**（`**太字**` / `Ctrl/Cmd + B`）
- *斜体*（`*斜体*` / `Ctrl/Cmd + I`）
- ***太字かつ斜体***（`***太字かつ斜体***`）
- ~~打ち消し線~~（`~~打ち消し線~~` / `Ctrl/Cmd + Shift + X`）
- ==ハイライト==（`==ハイライト==`）
- `インラインコード`（`` `コード` ``）
- 非表示コメント：ここにコメントがあります → %%このテキストは閲覧時・非アクティブ行では表示されません%%
- タグ：#tutorial #markdown/guide

## リストと折りたたみ

見出しや親リストの左側にカーソルを合わせると `▾` が表示され、配下を折りたためます。

- 親項目（左端ホバーで折りたたみ可能）
  - 子項目 A
  - 子項目 B
    - 孫項目
- タスクリスト
  - [x] 完了したタスク
  - [ ] 未完了のタスク（クリックで切替）

## コールアウト

> [!note] ノート
> 補足情報やメモを目立たせるときに使います。

> [!tip] ヒント
> `note` / `tip` / `info` / `warning` / `danger` / `quote` などの種別に対応しています。

> [!warning] 注意
> 重要な注意点や破壊的操作の案内に向いています。

> [!info]- 折りたたまれたコールアウト（クリックで開閉）
> 先頭を `> [!info]-` にすると初期状態で折りたたまれ、`+` にすると開いた状態で表示されます。

## テーブル

セルをクリックすると表の見た目のままインライン編集できます。

- `Tab` / `Shift + Tab` / `Enter` / 矢印キーでセル移動
- 表の **上端・左端** にカーソルを合わせると Grab ハンドルが表示され、ドラッグ並び替えやメニュー操作ができます
- 表の **右端・下端** にカーソルを合わせると `+` ボタンで列・行を追加できます

| 機能 | 記法 | 用途 |
| :--- | :---: | ---: |
| **強調** | `**text**` | 重要箇所 |
| ==ハイライト== | `==text==` | マーカー |
| `コード` | `` `code` `` | 識別子 |

## コードブロック

バッククォート 3 つと言語名で囲むと、シンタックスハイライト付きのコードブロックを書けます：

```rust
fn greet(name: &str) -> String {
    format!("Hello, {name}!")
}
```

## 数式と Mermaid 図

インライン数式は $E = mc^2$ のように `$...$` で書けます。ブロック数式は `$$` で囲みます：

$$
\sum_{i=1}^{n} i = \frac{n(n + 1)}{2}
$$

Mermaid 図もそのまま描画できます：

```mermaid
flowchart LR
    Write["Markdown で書く"] --> Encrypt["端末で暗号化"]
    Encrypt --> Sync["リアルタイム同期"]
```

## リンク・ブロック参照・脚注

- 別ノートへのリンク：[[ようこそ RefMD へ]]
- 同一ノート内の見出しリンク：[[#テーブル]]
- ブロック ID への参照：[[#^sample-block]]
- 脚注の参照[^1]（クリックすると末尾の定義へジャンプします）とインライン脚注^[このように文中に直接脚注を書くこともできます]

この行にはブロック ID が付いています。 ^sample-block

## ノート埋め込みのサンプル

このセクションは [[ようこそ RefMD へ]] の中から `![[Markdown 記法ガイド#ノート埋め込みのサンプル]]` で埋め込まれています。内容を編集すると埋め込み先にも反映されます。

[^1]: 脚注の定義は `[^1]: 説明` の形式で記述します。
"#,
};

pub(super) const EN_WELCOME: StarterDoc = StarterDoc {
    title: "Welcome to RefMD",
    body: r#"---
tags:
  - tutorial
---

# Welcome to RefMD

RefMD is a Markdown workspace with **end-to-end encryption (E2EE)** and **real-time collaboration**.

> [!tip] Getting started
> This is an ordinary document. Feel free to edit it, try things out, or delete it whenever you like.

## Quick start

Click the checkboxes below as you try the basics:

- [ ] Click any line to try **Live Preview** editing in place
- [ ] Switch between **Live Preview / Source / Split / View** using the top bar or `Ctrl/Cmd + E`
- [ ] Open the **Command Palette** with `Ctrl/Cmd + K` (or `Ctrl/Cmd + P`)
- [ ] Open [[Markdown Guide]] to explore tables, callouts, math, Mermaid diagrams, and more

## Connect your notes

Type `[[` anywhere to autocomplete and link to another note in your workspace:

- Browse all supported syntax → [[Markdown Guide]]
- Jump straight to a heading → [[Markdown Guide#Tables]]

### Embedded note preview

Write `![[Note#Heading]]` to embed content from another note inline:

![[Markdown Guide#Note Embed Sample]]

## Highlights

- **Multi-device sync & E2EE**: Notes are encrypted on your device before syncing; the server cannot read them.
- **Sharing & comments**: Invite workspace members, share read/write links, and discuss text inline with comment threads.
- **Plugins**: Enable Mermaid diagrams, math rendering, and extensions from Settings → Plugins.
"#,
};

pub(super) const EN_GUIDE: StarterDoc = StarterDoc {
    title: "Markdown Guide",
    body: r#"---
tags:
  - tutorial
  - markdown
author: RefMD
---

# Markdown Guide

This note showcases the Markdown features supported in RefMD. Click any block to edit it in place and see how it works.

## Inline formatting

- **Bold** (`**Bold**` / `Ctrl/Cmd + B`)
- *Italic* (`*Italic*` / `Ctrl/Cmd + I`)
- ***Bold and italic*** (`***Bold and italic***`)
- ~~Strikethrough~~ (`~~Strikethrough~~` / `Ctrl/Cmd + Shift + X`)
- ==Highlight== (`==Highlight==`)
- `Inline code` (`` `code` ``)
- Hidden comment: there is a comment here → %%This text is hidden when not editing this line%%
- Tags: #tutorial #markdown/guide

## Lists and folding

Hover the left edge of a heading or parent list item to click `▾` and fold its section.

- Parent item (hover on the left to fold)
  - Child A
  - Child B
    - Grandchild
- Task list
  - [x] Completed task
  - [ ] Open task (click to toggle)

## Callouts

> [!note] Note
> Use callouts to highlight context, notes, or key takeaways.

> [!tip] Tip
> Supported types include `note`, `tip`, `info`, `warning`, `danger`, and `quote`.

> [!warning] Warning
> Great for caveats or destructive actions.

> [!info]- Collapsible callout (click to expand)
> Start with `> [!info]-` to fold by default, or `+` to start expanded.

## Tables

Click any cell to edit inline while keeping the table layout:

- Move between cells with `Tab`, `Shift + Tab`, `Enter`, or arrow keys
- Hover the **top or left edge** for Grab handles to drag-reorder or open the row/column menu
- Hover the **right or bottom edge** for `+` buttons to add columns or rows

| Feature | Syntax | Purpose |
| :--- | :---: | ---: |
| **Emphasis** | `**text**` | Key points |
| ==Highlight== | `==text==` | Marking |
| `Code` | `` `code` `` | Identifiers |

## Code blocks

Use fenced code blocks with a language name for syntax highlighting:

```rust
fn greet(name: &str) -> String {
    format!("Hello, {name}!")
}
```

## Math and Mermaid diagrams

Write inline math like $E = mc^2$ with `$...$`, and display math with `$$`:

$$
\sum_{i=1}^{n} i = \frac{n(n + 1)}{2}
$$

Render Mermaid diagrams directly from fenced blocks:

```mermaid
flowchart LR
    Write["Write in Markdown"] --> Encrypt["Encrypt locally"]
    Encrypt --> Sync["Sync in real time"]
```

## Links, block references, and footnotes

- Link to another note: [[Welcome to RefMD]]
- Jump to a heading in this note: [[#Tables]]
- Jump to a block ID: [[#^sample-block]]
- Footnote reference[^1] (click to jump to its definition) and inline footnote^[You can also write footnotes inline like this]

This line carries a trailing block identifier. ^sample-block

## Note Embed Sample

This section is embedded inside [[Welcome to RefMD]] via `![[Markdown Guide#Note Embed Sample]]`. Edits here automatically appear wherever it is embedded.

[^1]: Define footnotes anywhere using `[^1]: Description`.
"#,
};
