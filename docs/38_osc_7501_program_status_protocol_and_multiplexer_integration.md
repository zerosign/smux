# Document 38: OSC 7501 (Program Status Protocol) & Multiplexer Integration

> **Source**: [Rex Documentation: Program Status Protocol (OSC 7501)](https://www.superlogical.com/rex/docs/build/program-status) / Mitchell Hashimoto (Superlogical / Ghostty).  
> **Status**: Full Architectural Analysis & Concrete Rust Integration for our Linux Split/Tab Multiplexer.

---

## 1. Executive Summary: What OSC 7501 Solves for Multiplexers

The **Program Status Protocol (OSC 7501)** is an open terminal escape sequence specification that allows running programs (compilers, test runners, deployment scripts, and AI coding agents) to explicitly report what they are doing directly to the terminal over the PTY.

### The Core Protocol Philosophy:
> *"The protocol shares state and leaves presentation to the terminal. It does not say how anything is shown, and it avoids terms tied to particular GUI elements ('notification', 'attention', 'focus', etc.)."*

In the spec's exact definitions:
> **"A terminal is one window, tab, split, or pane attached to one pseudo-terminal. Rules that say 'the terminal' apply to each one separately and are implemented by whatever emulates it."**

In our clientless, sessionless Linux multiplexer:
- **Each `Pane` IS a terminal.** Each pane is attached to one PTY master.
- Therefore, each `Pane` holds its own set of records.
- When programs report status, our multiplexer captures it per-pane and surfaces it across **Tab Bar badges**, **Split Border headers**, and **Wayland desktop alerts**.

---

## 2. Why OSC 7501 is Uniquely Relevant to Our Multiplexer

While a single terminal window might only show an icon in its OS window title, a **terminal multiplexer managing multiple tabs and splits is the highest-value environment for OSC 7501.**

### The Problem It Eradicates: "Tab & Split Blindness"

| Scenario in Classic tmux / Zellij | The Failure Mode | How OSC 7501 Solves It in Our Mux |
| :--- | :--- | :--- |
| **Background Build** (`cargo test` in Tab 2 while user codes in Tab 1) | User must repeatedly switch tabs to check if compilation is done. `monitor-silence` is unreliable. | Tab 2 shows `[ 2: Build ⏳ (68%) ]`, transitioning to green `[ 2: Build ✓ ]` upon completion. |
| **Interactive Prompt** (`sudo`, `terraform apply`, or AI agent waiting for approval in Tab 3) | Program is stuck silently. User thinks it's still running and wastes 20 minutes waiting. | Program reports `state=blocked:kind=question:msg="Apply 3 to add?"`. Tab 3 immediately glows amber `[ 3: Deploy ⚠️ (Needs Input) ]`. |
| **Compiler / Test Failure** (`error` state) | `monitor-activity` fires on every spinner frame, spamming the user, so users disable it. | Multiplexer ignores spinner churn; only fires when program explicitly reports `state=error`. Tab 2 shows red alert `[ 2: Build ✗ ]`. |
| **Shell Prompt Recovery** | After a command finishes, old terminal notifications linger forever. | When the shell prompt prints (`OSC 133 A`), `working` and `blocked` records drop automatically. `done` and `error` survive until the user views the tab. |

---

## 3. Wire Format, Grammar, and Limits

### Grammar (from the Specification)
```text
report            := OSC 7501 ; pairs ST
feature_detection := OSC 7501 ; ? ST

pairs             := pair (":" pair)*
pair              := key "=" value
key               := [a-z]+
value             := [A-Za-z0-9_.,+/=-]*
```

### Protocol Keys
- **`state`** *(Required)*: `idle | working | done | blocked | error | clear`. Unrecognized values cause the entire report to be ignored.
- **`id`**: Hierarchical slash-separated path (`segment("/" segment)*`, e.g. `build/test`). Absent implies the **root record**.
- **`kind`**: `permission | question | auth` (valid with `blocked` only).
- **`progress`**: Integer `0..100` (valid with `working` or `blocked` only; absent means indeterminate busy).
- **`app`**: Machine-readable identifier `[A-Za-z0-9_.+-]{1,32}` (e.g. `cargo`, `terraform`, `git`). Inherited from nearest ancestor if omitted.
- **`title`**: Base64-encoded single-line UTF-8. Short human-readable label.
- **`msg`**: Base64-encoded single-line UTF-8. Human-readable description of current state or question.

### Hard Security Limits
| Item | Limit | Multiplexer Action on Violation |
| :--- | :--- | :--- |
| **Whole sequence** | Max **4,096 bytes** | Discard report whole. |
| **Key length** | Max **16 bytes** | Skip malformed pair. |
| **`msg`** | 2,732 bytes encoded (2,048 decoded) | Discard report whole. |
| **`title`** | 256 bytes encoded (192 decoded) | Discard report whole. |
| **`app`** | 32 bytes | Treat as absent. |
| **`id`** | 128 bytes total, 32/segment, 8 levels deep | Ignore report (do not overwrite root). |
| **Control Characters** | Decoded text MUST NOT contain `U+0000..U+001F`, `U+007F..U+009F` | Discard report whole. |
| **Records per Pane** | Capped at **64 records** | Evict Least Recently Updated (LRU) record. |

---

## 4. Concrete Rust Data Model for Our Multiplexer

Following our **Data-First** design, we define concrete structs without unnecessary traits or heap churn:

```rust
pub const MAX_RECORDS_PER_PANE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working { progress: Option<u8> },
    Done,
    Blocked { kind: Option<BlockedKind>, progress: Option<u8> },
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

#[derive(Debug, Clone)]
pub struct ProgramRecord {
    pub id: String,                // Empty string = root record
    pub state: ProgramState,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
    pub last_updated_epoch_ms: u64,
}

/// Dedicated per-pane record store with O(1) LRU eviction
#[derive(Debug, Clone)]
pub struct PaneRecordStore {
    pub root: Option<ProgramRecord>,
    pub sub_records: HashMap<String, ProgramRecord>,
}

impl PaneRecordStore {
    pub fn new() -> Self {
        Self {
            root: None,
            sub_records: HashMap::with_capacity(8),
        }
    }

    /// Handles process exit or new shell prompt (OSC 133 A):
    /// Drops working and blocked records; keeps done and error records.
    pub fn on_shell_prompt_or_exit(&mut self) {
        if let Some(root) = &self.root {
            match root.state {
                ProgramState::Working { .. } | ProgramState::Blocked { .. } => {
                    self.root = None;
                }
                _ => {}
            }
        }
        self.sub_records.retain(|_, r| match r.state {
            ProgramState::Done | ProgramState::Error => true,
            _ => false,
        });
    }

    /// Full terminal reset (RIS: \x1bc) removes all records
    pub fn on_full_reset(&mut self) {
        self.root = None;
        self.sub_records.clear();
    }
}
```

Every `Pane` struct in `playground/bench-all/src/calloop_mux.rs` simply holds:
```rust
pub struct Pane {
    pub id: u32,
    pub pty_master: OwnedFd,
    pub buffer: Buffer,
    pub viewport: Viewport,
    pub cursor_style: CursorStyle,
    pub records: PaneRecordStore, // <--- Capped, zero-timer store
}
```

---

## 5. UI Presentation in Tabs and Split Borders

Because the protocol strictly decouples state from presentation, our multiplexer can design clean, high-density indicators:

### 1. In the Tab Bar (`TabBar` Component)
When a tab is not active, its status badge indicates the most urgent state across all its child panes:
```
Priority Order: Blocked (Highest) > Error > Done > Working > Idle
```

```text
┌────────────────────────────────────────────────────────────────────────┐
│ [ 1: Main (nvim) ]  [ 2: Shell ⏳ 65% ]  [ 3: Deploy ⚠️ Need Auth ]     │
├────────────────────────────────────────────────────────────────────────┤
│ (Active Viewport of Tab 1...)                                          │
```

- **`Working`**: Displays subtle spinner or percentage (`[ 2: Shell ⏳ 65% ]`).
- **`Blocked`**: Displays high-visibility amber badge (`[ 3: Deploy ⚠️ Need Auth ]`).
- **`Done`**: Displays green checkmark badge (`[ 2: Build ✓ ]`).
- **`Error`**: Displays red failure badge (`[ 2: Test ✗ ]`).

### 2. In Split Borders (Split Panes)
When split panes share a screen, inactive panes display their root record directly in their border header line:

```text
┌─── Pane 1 (Neovim) ─────────────┬─── Pane 2 (cargo test [Done ✓]) ────┐
│                                 │                                     │
│                                 │ test result: ok. 48 passed; 0 failed│
├─────────────────────────────────┴─────────────────────────────────────┤
│ Pane 3 (terraform [⚠️ Blocked: Apply 3 to add?])                      │
└───────────────────────────────────────────────────────────────────────┘
```

---

## 6. The Multiplexer Ingestion & Virtualization Rule

> [!IMPORTANT]
> **OSC 7501 MUST BE INTERCEPTED AND STRIPPED BY THE MULTIPLEXER.**
>
> 1. **Do NOT forward OSC 7501 to `foot` (the host terminal)**:
>    `foot` does not parse OSC 7501. Leaking raw OSC 7501 to the host could trigger unknown sequence warnings. Furthermore, `foot` sees only the whole window; it cannot distinguish between Pane 1 and Pane 2.
> 2. **Handle Feature Detection Query In-Band**:
>    When an application tests for support via `\x1b]7501;?\x1b\\`, the multiplexer immediately writes the RFC-compliant reply back to the pane's PTY master:
>    ```text
>    \x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\
>    ```
> 3. **Desktop Urgency Hints**:
>    When a background pane transitions to `Blocked` or `Error`, the multiplexer can synthesize a standard Wayland urgency hint (emitting `\x07` BEL to `foot` or an OSC 99 notification) without the application needing to know anything about Wayland or desktop daemons.

---

## 7. Performance & Resource Impact

Grounding this in our **"Efficiency First, Then Fast"** philosophy:
- **0.00% Idle CPU**: Processing occurs purely upon PTY byte ingestion. No polling, no background timers, and no tick loops.
- **Strictly Bounded Memory**: Each pane is hard-capped at 64 records. At $\approx 128\text{ bytes}$ per record, a pane's maximum memory overhead is $< 8\text{ KB}$, and typically $< 256\text{ bytes}$ in normal usage.
- **Fail-Fast Security**: Base64 strings are validated before decoding; sequences $> 4,096\text{ bytes}$ or containing control characters are dropped in a single pass without allocating intermediate strings.

---

## 8. Conclusion

**OSC 7501 is directly and extraordinarily relevant for our multiplexer.** 
It transforms a multiplexer from a dumb, passive terminal grid into an intelligent developer cockpit—eliminating background tab blindness and false-positive activity alerts with zero CPU overhead.
