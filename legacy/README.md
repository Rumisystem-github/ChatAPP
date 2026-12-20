# rumichat-legacy

古い環境向けの別バイナリ。本体は最新環境向け、こちらは古い環境向け。
TLSだけは最新を使う。

対応目標:
- macOS 10.0まで
- Windows XPまで
- Linuxは対象外

GTK3ではXP / macOS 10.0に届かないため、UIはプラットフォーム別
(Windows: Win32、macOS: Carbon) かGTK2系を検討する。
