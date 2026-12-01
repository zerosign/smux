# 59. Emoji Presentation (VS16), Nerd Font PUA, and Width Alignment Architecture

## 1. Problem Statement & Telemetry Analysis

### 1.1 The Visual Artifacts
When running rich CLI / TUI tools such as `opencode` or scripts printing status indicators within `smux`, visual corruption was observed:
1. **Orphaned Closing Parentheses/Brackets**: Lines containing terminal output such as `print(f" 󰏫  Loaded ...")`, `print(" ⚠️  Google Sheets...")`, or `print("\n✨ Done!...")` left behind orphaned closing characters (e.g. `)`, `)")`) floating on the right side of the screen.
2. **Horizontal Phase Desynchronization**: Text printed on the same line following emojis or symbols was displaced horizontally to the right on the physical host terminal, while `smux`'s internal virtual grid placed it 1 column to the left.
3. **Imperfect Line Erases**: Redraws or line erasures via `EL` (`CSI K`) failed to clear the trailing characters on the physical display because the host terminal's hardware cursor was in a different column than `smux`'s virtual cursor.

---

## 2. Root Cause Analysis

### 2.1 Variation Selector 16 (`\u{FE0F}`) Emoji Presentation
In the Unicode standard (UTS #51):
- Characters like `⚠️` (`U+26A0` `WARNING SIGN`) have default East Asian Width `Neutral` (`N`) or `Narrow`, meaning standard `unicode_width` evaluates `U+26A0` as **width = 1** (textual presentation: ⚠).
- When followed by `U+FE0F` (Variation Selector 16 / VS16), the sequence requests **emoji presentation** (⚠️).
- Modern terminal emulators (Foot, Kitty, Ghostty, WezTerm, Alacritty) render emoji-presented symbols as **2-column wide** characters.
- In `smux/src/vte/mod.rs`, `print_char` processed `\u{26A0}` as width 1, advancing `cursor.pos.col` by 1.
- When `\u{FE0F}` arrived, it was classified as `is_extender` or zero-width. However:
  1. If grapheme clustering (Mode 2027) was not enabled by the client app, `\u{FE0F}` was ignored without modifying the preceding cell's width.
  2. The preceding cell remained `width = 1`, while the host terminal advanced its cursor by **2**.
- This introduced an irreversible **1-column phase shift** for every character following `⚠️` on that line.

### 2.2 Miscellaneous Emoji & Dingbat Fast-Paths
Symbols such as `✨` (`U+2728` `SPARKLES`) and various Dingbats (`0x2600..=0x27BF`) are often classified with ambiguous or varying widths depending on Unicode version and terminal font fallbacks:
- `fast_char_width` in `src/vte/screen.rs` accelerated CJK ideographs and box-drawing characters, but Dingbats and Emojis fell through to `unicode_width::UnicodeWidthChar::width(c)`.
- Explicit recognition of modern emoji ranges ensures predictable 2-cell allocation and pairing with `FLAG_WIDE_SPACER`.

### 2.3 Private Use Area (PUA) & Nerd Font Icons
Icons from font patchers (such as `U+F03EB` `󰏫` in Supplementary Private Use Area-A) have East Asian Width `Ambiguous` (`A`) or Private Use, evaluated by `unicode_width` as width 1. Terminal emulators often allow custom 2-cell glyph spacing or standard spacing, causing cursor drifts if not tracked consistently.

---

## 3. Architecture & Implementation Specification

### 3.1 Dynamic Promotion on VS16 (`\u{FE0F}`)
When `c == '\u{FE0F}'` is received in `print_char`:
1. Inspect the immediately preceding cell on the active row (`col - 1`).
2. If the previous cell has `width == 1` and `flags == 0`:
   - Promote its width: `prev_cell.width = 2`.
   - Place a spacer cell in the current column:
     ```rust
     let mut spacer = TerminalCell::new(' ', prev_cell.fg_color, prev_cell.bg_color);
     spacer.attr = prev_cell.attr;
     spacer.width = 0;
     spacer.flags = FLAG_WIDE_SPACER;
     grid.screen.cells[idx] = spacer;
     ```
   - Advance cursor: `grid.cursor.pos.col += 1`.
   - Mark the row wide: `grid.mark_row_wide(row)`.
   - Update damage: `viewport.damage.mark_row(row)`.
   - Update viewport cursor position.

```
Before VS16:
[ Col 0: '⚠' (width: 1) ] [ Col 1: Cursor ]

After VS16:
[ Col 0: '⚠' (width: 2) ] [ Col 1: ' ' (spacer, width: 0, flag: 1) ] [ Col 2: Cursor ]
```

### 3.2 Guarding Overwrites and Erases
- When a wide character or continuation spacer is overwritten by a single-width character or an erase operation (`EL` / `ECH`), the paired half must be cleanly wiped to prevent leaving orphaned spacers or shifted text.
- In `simd.rs`, verify that when differential scanning bridges gaps or blanks spaces, cells with `FLAG_WIDE_SPACER` do not cause skipped columns that leave remnants on the physical display.

---

## 4. Verification Plan

1. **Unit Tests in `src/vte/tests.rs`**:
   - `test_vte_vs16_warning_sign_promotion`: Stream `"\u{26A0}\u{FE0F}"`, verify cell 0 is width 2, cell 1 is `FLAG_WIDE_SPACER`, and cursor is at column 2.
   - `test_vte_vs16_text_alignment`: Stream `"print(' ⚠️ Google Sheets')\n"`, verify `'G'` aligns at the expected column without trailing phase drift.
   - `test_vte_vs16_line_end_wrap`: Verify behavior when VS16 arrives near the right screen edge.
2. **Regression Testing**:
   - Run full test suite: `cargo test` (all 110+ existing tests must pass).
   - Verify zero latency impact on standard 7-bit ASCII fast paths.
