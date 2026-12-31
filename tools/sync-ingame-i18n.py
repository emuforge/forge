#!/usr/bin/env python3
"""Sync the in-game 16-locale i18n subset from emuforge/frontend into forge-app.

Usage:
    python3 tools/sync-ingame-i18n.py [FRONTEND_I18N_DIR]

Extracts the `common`, `core_setting`, and `game_menu` namespaces across all 16
supported locales into `crates/forge-app/assets/i18n/<locale>.json` as compact
UTF-8 JSON so standalone cores and `wasmemu-ui.wasm` stay localized and lean.
"""

import json
import pathlib
import sys

LOCALES = (
    "en",
    "es",
    "pt",
    "fr",
    "de",
    "it",
    "nl",
    "pl",
    "ru",
    "tr",
    "vi",
    "da",
    "ja",
    "zh-CN",
    "zh-TW",
    "ko",
)
NAMESPACES = ("common", "core_setting", "game_menu")


def main() -> int:
    repo_root = pathlib.Path(__file__).resolve().parent.parent
    src_dir = (
        pathlib.Path(sys.argv[1]).resolve()
        if len(sys.argv) > 1
        else (repo_root.parent / "frontend" / "assets" / "i18n").resolve()
    )
    dst_dir = repo_root / "crates" / "forge-app" / "assets" / "i18n"
    dst_dir.mkdir(parents=True, exist_ok=True)

    total = 0
    for loc in LOCALES:
        src = src_dir / f"{loc}.json"
        if not src.exists():
            print(f"error: missing {src}", file=sys.stderr)
            return 1
        data = json.loads(src.read_text(encoding="utf-8"))
        subset = {ns: data[ns] for ns in NAMESPACES if ns in data}
        out = json.dumps(subset, ensure_ascii=False, separators=(",", ":")) + "\n"
        (dst_dir / f"{loc}.json").write_text(out, encoding="utf-8")
        total += len(out.encode("utf-8"))

    print(
        f"Synced {len(LOCALES)} in-game locale catalogs into {dst_dir} "
        f"({total / 1024:.1f} KB total)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
