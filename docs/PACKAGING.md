# Packaging & Distribution — Desktop (Windows/macOS/Linux), Mobile (iOS/Android), & PWA

## 1. Zero-Fee PWA (iOS / iPadOS / Android / Desktop)
`web/public/manifest.webmanifest` and `web/public/sw.js` are bundled into `web/dist` and served by `harnessd`.
The page loads only TOOL's own files: `harnessd` says so to the browser with each of them, so scripts and styles go in files, not into the page.
- **iPhone / iPad:** Open the Harness URL in Safari → **Share → Add to Home Screen** (no $99/yr Apple Developer Program fee required).
- **Android / Desktop:** Click **Install App** in the browser address bar.

## 2. Portable Release Archive (Linux / macOS / Windows)
```bash
./scripts/package-release.sh
```
Produces `dist/harness-0.1.0-<os>-<arch>.tar.gz` and `dist/SHA256SUMS.txt` containing the optimized `harnessd` release binary, built PWA (`web/dist`), shared-session CLI (`adapters/cli/harness-cli.mjs`), and Node/TS sidecar (`adapters/node-sidecar/index.mjs`).

## 3. Tauri 2 Native Desktop & Mobile Installers (`web/src-tauri/`)
- **Windows (MSI / NSIS):** `cd web && npm run tauri:build` (on Windows 10/11 with WebView2 + Rust MSVC).
- **macOS (DMG / .app):** `cd web && npm run tauri:build` (on macOS; notarization requires Apple Developer ID).
- **Linux (.deb / .AppImage):** Install `libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf`, then `cd web && npm run tauri:build`.
- **Android (APK / AAB):** `cd web && npx @tauri-apps/cli@2 android init && npm run tauri:android`.
- **iOS / iPadOS (IPA):** `cd web && npx @tauri-apps/cli@2 ios init && npm run tauri:ios` (on macOS with Xcode).

Automated cross-platform builds for Windows, macOS, Linux, and Android are configured in `.github/workflows/release.yml`.
