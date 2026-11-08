# SIMD Abstractions and Rust Crates for Differential Double-Buffering

This document evaluates the modern Rust SIMD ecosystem to determine how best to abstract line diffing (`AVX2`, `SSE4.2`, and `NEON`) with **zero runtime overhead**, comparing **`std::simd` (Portable SIMD)**, **`wide`**, **`pulp`**, **`multiversion`**, and **zero-dependency autovectorization (`u128`)**.

---

## 1. The Differential Diffing Problem in Rust

Our screen buffer is composed of 16-byte `TerminalCell` structs:
```rust
#[repr(C, align(16))]
pub struct TerminalCell {
    pub codepoint: u32,
    pub attr: u16,
    pub width: u8,
    pub flags: u8,
    pub fg_color: u32,
    pub bg_color: u32,
}
```

For a 160-column terminal row, we need to compare `front_row: [TerminalCell; 160]` against `back_row: [TerminalCell; 160]` ($160 \times 16 = 2,560$ bytes per row).
- Using scalar comparisons checks 1 byte or 1 struct at a time (slow).
- Using SIMD compares **32 bytes (2 cells) or 64 bytes (4 cells)** in a single CPU cycle.

---

## 2. Evaluation of SIMD Options in Rust

```mermaid
flowchart TD
    START["SIMD Architecture Choice in Rust"] --> NIGHTLY{"Can we use Nightly Rust?"}
    
    NIGHTLY -->|Yes| PORTABLE["Option 1: std::simd (Portable SIMD)\n- Official Rust standard library\n- Zero cost, cleanest syntax\n- Target-independent (x86_64, aarch64, wasm)"]
    
    NIGHTLY -->|No (Strict Stable)| RUNTIME{"Do you need runtime CPU dispatch?"}
    
    RUNTIME -->|Yes (Single Binary for all CPUs)| PULP["Option 2: pulp or multiversion\n- Safe runtime AVX2/SSE/NEON detection\n- Zero branch inside inner loop"]
    RUNTIME -->|No (Pure Stable Ergonomics)| WIDE["Option 3: wide crate\n- Zero dependencies, no_std\n- Plain structs (u8x32, u32x8)\n- Works on stable Rust"]
    
    RUNTIME -->|Zero Crates / Pure Std| U128["Option 4: bytemuck + u128 chunks\n- Cast 16B Cell to u128\n- LLVM autovectorizes to AVX2\n- 100% safe, stable, zero crates"]
```

---

### Option 1: `std::simd` (Portable SIMD) — The Gold Standard (Nightly)

Part of the official Rust project (`#![feature(portable_simd)]`). It abstracts SIMD registers across `x86_64` (AVX-512, AVX2, SSE4.2), `aarch64` (NEON), and `wasm32` with **zero overhead**.

```rust
#![feature(portable_simd)]
use std::simd::prelude::*;
use std::simd::u8x32;

/// Compare 32 bytes (2 TerminalCells) at a time using Portable SIMD
#[inline(always)]
pub fn diff_cells_portable_simd(a: &[TerminalCell], b: &[TerminalCell]) -> Option<usize> {
    assert_eq!(a.len(), b.len());
    
    let a_bytes: &[u8] = bytemuck::cast_slice(a);
    let b_bytes: &[u8] = bytemuck::cast_slice(b);

    let mut offset = 0;
    while offset + 32 <= a_bytes.len() {
        let va = u8x32::from_slice(&a_bytes[offset..offset + 32]);
        let vb = u8x32::from_slice(&b_bytes[offset..offset + 32]);

        // Compiles down directly to vpcmpeqb on x86_64, or cmeq on aarch64
        let mask = va.simd_eq(vb);
        
        if !mask.all() {
            // Mismatch found! Convert byte offset back to cell index (offset / 16)
            return Some(offset / 16);
        }
        offset += 32;
    }
    None
}
```

- **Assembly output on x86_64 (`-C target-cpu=haswell`)**:
  ```asm
  vmovdqu ymm0, ymmword ptr [rdi + rdx]
  vpcmpeqb ymm0, ymm0, ymmword ptr [rsi + rdx]
  vpmovmskb eax, ymm0
  cmp eax, -1
  jne .Lfound_diff
  ```
- **Pros**: Perfectly idiomatic, standardized, zero runtime abstraction cost.
- **Cons**: Requires nightly compiler flag until stabilization.

---

### Option 2: `wide` Crate — Best for Stable Rust

If you must remain on **Stable Rust**, the [`wide`](https://crates.io/crates/wide) crate is the most lightweight, zero-dependency SIMD abstraction available.

```rust
use wide::u8x32;

pub fn diff_cells_wide(a: &[TerminalCell], b: &[TerminalCell]) -> Option<usize> {
    let a_bytes: &[u8] = bytemuck::cast_slice(a);
    let b_bytes: &[u8] = bytemuck::cast_slice(b);

    for (chunk_idx, (chunk_a, chunk_b)) in a_bytes
        .chunks_exact(32)
        .zip(b_bytes.chunks_exact(32))
        .enumerate() 
    {
        let va = u8x32::from(chunk_a);
        let vb = u8x32::from(chunk_b);

        // Bitwise SIMD comparison
        let cmp = va.cmp_eq(vb);
        
        // In wide, if all bytes match, all bits are set
        let array: [u8; 32] = cmp.into();
        if array != [0xFF; 32] {
            return Some(chunk_idx * 2); // 2 cells per 32-byte chunk
        }
    }
    None
}
```

- **Pros**: Works on stable Rust; `#![no_std]` compatible; zero external dependencies; clean API.
- **Cons**: Slightly less flexible than `std::simd` for dynamic bitmask manipulations.

---

### Option 3: `pulp` or `multiversion` — Best for Runtime Target Dispatch

If you compile a generic x86_64 binary and distribute it, users may run it on an old CPU (supporting only SSE4.2) or a modern CPU (supporting AVX2).
- If you compile with `-C target-cpu=native`, the binary won't run on older machines.
- If you compile for generic x86_64, the compiler uses baseline SSE2 (16 bytes).

[`multiversion`](https://crates.io/crates/multiversion) generates multiple specialized functions at compile time and selects the fastest at startup via runtime CPUID:

```rust
#[multiversion::multiversion(
    targets(
        "x86_64+avx2+bmi2",
        "x86_64+sse4.2",
        "aarch64+neon"
    )
)]
pub fn diff_row_fast(a: &[TerminalCell], b: &[TerminalCell]) -> Option<usize> {
    // Write high-level slice comparison here; multiversion automatically
    // compiles specialized AVX2 and SSE4.2 loops and selects the best one!
    for (i, (ca, cb)) in a.iter().zip(b.iter()).enumerate() {
        if ca != cb {
            return Some(i);
        }
    }
    None
}
```

---

### Option 4: Zero-Crate Autovectorization via `u128` (Pure Stable Rust)

Because our `TerminalCell` is **exactly 16 bytes**, it matches the width of a `u128` integer!
Rust's LLVM backend can automatically vectorize chunks of `u128` or `[u64; 2]` into 256-bit AVX2 vector instructions without needing any SIMD crates at all.

```rust
/// Zero-dependency, 100% Safe, Stable Rust SIMD comparison
pub fn diff_row_autovec(front: &[TerminalCell], back: &[TerminalCell]) -> Option<usize> {
    assert_eq!(front.len(), back.len());

    // Cast 16-byte TerminalCell slices directly to u128 slices
    let f_u128: &[u128] = bytemuck::cast_slice(front);
    let b_u128: &[u128] = bytemuck::cast_slice(back);

    // LLVM automatically unrolls this loop and emits AVX2 (vmovdqu + vpcmpeqq)
    for (idx, (&f, &b)) in f_u128.iter().zip(b_u128.iter()).enumerate() {
        if f != b {
            return Some(idx); // Cell index
        }
    }
    None
}
```

---

## 3. Comparative Summary & Recommendation

| Approach | Compiler Requirement | Dependencies | Runtime CPU Detection | Overhead | Recommendation |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`std::simd`** | Nightly (`feature(portable_simd)`) | None (Rust std) | Compile-time target | **Zero** | **Best for clean, modern Rust** if nightly is acceptable. |
| **`wide`** | Stable Rust | `wide` (no other deps) | Compile-time target | **Zero** | **Best standalone SIMD crate on stable**. |
| **`multiversion`** | Stable Rust | `multiversion` macro | **Automatic (CPUID)** | **Zero** (1 branch on init) | **Best for distributable release binaries**. |
| **`u128` Autovec** | Stable Rust | `bytemuck` (or raw ptr) | Handled by LLVM | **Zero** | **Best for zero-dependency minimalism**. |

### Practical Verdict for Our Multiplexer
1. **If using Nightly Rust**: Adopt **`std::simd`**. It represents the official future of SIMD in Rust, requires no external crates, and produces optimal AVX2/NEON instructions.
2. **If using Stable Rust**: Use **`wide`** for explicit SIMD vectors, or use **`bytemuck` + `u128` chunks** which gives free AVX2 autovectorization from LLVM with zero unsafe code.
