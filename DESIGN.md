---
version: alpha
name: Sumi / voice-desk
description: 複数 TTS エンジンを束ねる統合音声制作スタジオ voice-desk のデザインシステム（Sumi / Kinari 共通意匠規則）。
colors:
  primary: "#2fb59b"
  accent: "#2fb59b"
  accent-subtle: "rgba(47, 181, 155, 0.14)"
  surface: "#111416"
  surface-raised: "#1d2227"
  on-surface: "#e8eef2"
  muted: "#8d99a6"
  border: "#2c333b"
  scrim: "rgba(6, 9, 11, 0.65)"
  link: "#67d9c2"
  danger: "#f06a6a"
  danger-subtle: "#331b1d"
  wash-base: "#161a1e"
  wash-raised: "#161a1e"
  hover-1: "#242a30"
  hover-2: "#2c333b"
typography:
  title:
    fontFamily: system-ui
    fontSize: 17px
    fontWeight: 600
    lineHeight: 1.3
  body:
    fontFamily: system-ui
    fontSize: 15px
    fontWeight: 400
    lineHeight: 1.5
  body-sm:
    fontFamily: system-ui
    fontSize: 14px
    fontWeight: 400
    lineHeight: 1.5
  label:
    fontFamily: system-ui
    fontSize: 14px
    fontWeight: 500
    lineHeight: 1.2
  caption:
    fontFamily: system-ui
    fontSize: 12px
    fontWeight: 400
    lineHeight: 1.4
rounded:
  sm: 6px
  md: 8px
  lg: 12px
  full: 9999px
spacing:
  sp-1: 4px
  sp-2: 8px
  sp-3: 12px
  sp-4: 16px
  sp-5: 24px
components:
  icon-rail:
    backgroundColor: "{colors.wash-base}"
    textColor: "{colors.muted}"
    width: 68px
  context-bar:
    backgroundColor: "{colors.wash-raised}"
    textColor: "{colors.on-surface}"
    height: 44px
  hairline:
    backgroundColor: "{colors.border}"
    height: 1px
---

# voice-desk デザインシステム

## 雰囲気と原則

- `image-desk`・`video-desk` と同一の Sumi（暗色・既定）× Kinari（明色）グラファイト＋翡翠ティールを採用する。
- 整頓の 5 原則（IA 分離・空間予算・操作階層・境界とグルーピング・引き算）に従い、各画面の主操作（Primary 塗り）は 1 つに絞る。
- 再生⇄停止、一時停止⇄再開などの排他操作は 1 スロット切替にし、無効ボタンを並べない。
- 推定秒数・進捗・話速・シード・文字数・件数はすべて `tabular-nums` で揃える。

## 配色とテーマ

- **Sumi（暗色・既定）**: 面 `#111416`、ベース帯 `#161a1e`、カード `#1d2227`、入力 `#12161a`、境界 `#2c333b`（補助 `#22282f`）、文字 `#e8eef2`、補助 `#8d99a6`、アクセント `#2fb59b`（主ボタン文字 `#091d19`、暗色上テキスト `#67d9c2`）、危険 `#f06a6a`（面 `#331b1d`）。
- **Kinari（明色）**: 面 `#f7f6f2`、ベース帯 `#efeee8`、カード `#ffffff`、境界 `#dcdad2`（補助 `#e7e5de`）、文字 `#262b2d`、補助 `#5e676c`、アクセント `#167966`（主ボタン文字 `#ffffff`）、危険 `#b83227`（面 `#faeaea`）。
- テーマは `voice-desk:theme`（`dark` / `light`、未設定時は OS `prefers-color-scheme` 追従）で保存する。
- 再生音量は `voice-desk:playback-volume` に 0〜1 で保存する。

## シェルと空間予算

- 広幅（`>= 1024px`）は 68px 左アイコンレール固定常駐＋44px コンテキストバー（1 行厳守）。
- 狭幅（`< 1024px`、最小 320px）は 48px モバイルトップバー＋ドロワーへ収容し、横スクロールを出さない。
- コンテキストバーにはラベル切替と、生成中・一時停止中など行動が必要な状態のみを表示する。
- アイコン・favicon はグラファイト角丸タイル＋翡翠ティールの音声波形モチーフで統一する。

## アクセシビリティ

- WCAG 2.2 AA（通常文字 4.5:1 以上、UI 部品・境界・フォーカス 3:1 以上）を両テーマで満たす。
- すべての入力欄に可視ラベルを紐付け、キーボード操作と可視フォーカス（`:focus-visible`）を維持する。
- `prefers-reduced-motion: reduce` でアニメーションを無効化する。
