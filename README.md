# intact-state

Save states for emulators that still load after the saved structs gain, lose or reorder fields.

Each state carries a list of the fields it was written with, and loading matches them by name. So you can keep changing your emulator without breaking the states people already have.

You list the fields of each struct once, in a macro. If you add a field and forget to list it, the code doesn't compile.

It was made for the Intact emulator cores, such as [intact-gb](https://github.com/famio/intact-gb). It has no dependencies.

**Status:** 0.1. The API may still change between minor versions.

## Getting started

```sh
cargo add intact-state
```

It needs Rust 1.85 or later.

```rust
use intact_state::{Format, Header, StateError, fingerprint, snapshot, snapshot_enum};

#[derive(Clone, Copy, Default, PartialEq)]
enum Mode {
    #[default]
    Running,
    Halted,
}
snapshot_enum!(Mode { Running, Halted });

#[derive(Default)]
struct Cpu {
    pc: u16,
    registers: [u8; 8],
    mode: Mode,
}
snapshot!(Cpu {
    pc: u16,
    registers: [u8; 8],
    mode: Mode,
});

#[derive(Default)]
struct Machine {
    cpu: Cpu,
    ram: Vec<u8>,
    rom: Vec<u8>,
}
// The ROM comes from the cartridge, so states leave it out.
snapshot!(Machine { cpu: Cpu, ram: Vec<u8> } skip { rom });

// Eight bytes that mark a file as a state of this emulator, and a version to bump when a field
// keeps its name and type but changes its meaning.
const FORMAT: Format = Format::new(*b"MYEMU\0\0\0", 1);

impl Machine {
    fn new(rom: Vec<u8>) -> Self {
        Self { ram: vec![0; 0x2000], rom, ..Self::default() }
    }

    fn save(&self) -> Vec<u8> {
        let header = Header { model: 0, game: fingerprint(&self.rom) };
        let mut out = Vec::new();
        FORMAT.save(&mut out, header, true, self);
        out
    }

    fn load(&mut self, state: &[u8]) -> Result<(), StateError> {
        let state = FORMAT.open(state, true)?;
        if state.header().game != fingerprint(&self.rom) {
            return Err(StateError::OtherGame);
        }
        // Load into a fresh machine, so a state that fails leaves this one as it was.
        let mut fresh = Self::new(self.rom.clone());
        state.load(&mut fresh)?;
        *self = fresh;
        Ok(())
    }
}

fn main() -> Result<(), StateError> {
    let mut machine = Machine::new(vec![0; 0x8000]);
    machine.cpu.pc = 0x150;
    let state = machine.save();

    machine.cpu.pc = 0;
    machine.load(&state)?;
    assert_eq!(machine.cpu.pc, 0x150);
    Ok(())
}
```

- **`skip`** names the fields a state leaves out. Each field has to be in one list or the other.
- **`model` and `game`** are yours to fill in and compare, so you can refuse a state of another console or game before loading it.
- **`true`** in `save` and `open` adds and checks a checksum, which takes most of the time. Pass `false` to both for a state that stays in memory, such as one for rewinding.
- **A machine in several variables** saves as nested pairs, `(&cpu, (&ppu, &ram))`, and loads into `(&mut cpu, (&mut ppu, &mut ram))`.

## What an old state survives

| Change to your structs | Loading an older state |
| --- | --- |
| Fields or enum variants reordered | Loads |
| Field added | Loads, and the field keeps the value it had before loading* |
| Field removed | Loads, and the old value is passed over |
| Field renamed | Loads, but the old value is lost, as if one field was removed and another added |
| Struct renamed | Loads |
| Enum variant added | Loads |
| Enum variant removed or renamed | Loads, unless the state holds that variant: then refused with `Incompatible` |
| Field's type or array length changed | Refused with `Incompatible` |
| `Format`'s version bumped | Refused with `Incompatible` |

\* If the struct is inside an `Option` that was `None` or a list that was empty, the field gets its type's default.

## What it can save

- **Numbers:** `u8` to `u128`, `usize`, `i8` to `i64`, `f32` and `f64`
- **Other basics:** `bool`, arrays, pairs, `Box` and `Cell`
- **`Option`, `Vec` and `VecDeque`:** what they hold must implement `Default`
- **Structs** with named fields, through `snapshot!`
- **Enums** without data, through `snapshot_enum!`; they must implement `PartialEq`

Strings, maps, enums with data and generic types aren't supported. For those you can implement the `Snapshot` trait by hand. Build its `layout` from the layouts of supported types. If you make up a type name instead, older states stop loading once you remove a field of that type.

## Limits

- **List lengths:** a `Vec` or `VecDeque` that isn't empty before loading only takes a list of the same length. An empty one takes any length, so if your code relies on a maximum, check it after loading.
- **The list of fields:** it can be up to 64 KiB, nested up to 32 deep. Saving a larger one panics in a debug build; a release build saves a state that won't load. The Intact cores' lists take 3 to 6 KiB of each state.
- **Damage, not tampering:** a sealed state ends in a checksum (FNV-1a) that catches accidental damage. It doesn't prove who wrote the state, so check loaded values before using them as an index.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
