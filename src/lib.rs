//! Save states for emulators: every part of a machine writes and reads its own fields through
//! [`Snapshot`], and [`snapshot!`] lists them so a field left out fails to compile.
//!
//! A state carries the layout it was written with, and is read by it: fields are matched by
//! name, one the core no longer has is passed over, and one it has gained keeps the value of
//! a machine just started, or its type's default inside an `Option` or a list. A renamed field
//! is a lost one and a gained one.
//!
//! A core has one [`Format`], which saves its machine and opens what it saved. The README has a
//! whole example.

#![warn(missing_docs)]

use std::collections::VecDeque;
use std::fmt;

// Items a list may gain at a time, and as many as one of items that take no bytes may gain.
const GROWN_AT_ONCE: usize = 0x1000;
// The layouts of the cores so far are under 8 KiB and nest less than ten deep.
const MAX_LAYOUT_LEN: usize = 0x10000;
const MAX_LAYOUT_DEPTH: usize = 32;

/// Why a state was not taken or did not load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StateError {
    /// The machine has no game running to take a state of, or to put one into.
    NotRunning,
    /// Not one of these files at all.
    NotAState,
    /// Written in a way this core cannot read: another format, or a field of another type.
    Incompatible,
    /// Taken of another game.
    OtherGame,
    /// Damaged, or cut short.
    Corrupt,
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::NotRunning => "no game is running",
            Self::NotAState => "not a save state",
            Self::Incompatible => "saved by another version",
            Self::OtherGame => "saved for another game",
            Self::Corrupt => "damaged",
        })
    }
}

impl std::error::Error for StateError {}

/// What is left to read of a state.
pub struct Reader<'a> {
    bytes: &'a [u8],
    // Values of no size still to pass over before the state counts as damaged: a count in it may
    // say more of them than a reader could finish.
    empty_skips: usize,
}

impl<'a> Reader<'a> {
    /// Reads values alone, without the frame that [`Format::open`] checks.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            empty_skips: 2 * bytes.len() + 0x1000,
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], StateError> {
        if n > self.bytes.len() {
            return Err(StateError::Corrupt);
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], StateError> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    /// Checks that nothing is left to read.
    pub fn end(&self) -> Result<(), StateError> {
        self.bytes
            .is_empty()
            .then_some(())
            .ok_or(StateError::Corrupt)
    }

    // Whether a list grown to `len` items since `before` bytes were left is one a core wrote:
    // items that took no bytes are damage beyond a few, and would fill the memory.
    fn paid_for(&self, len: usize, before: usize) -> Result<(), StateError> {
        let paid = len <= GROWN_AT_ONCE.max(before - self.bytes.len());
        paid.then_some(()).ok_or(StateError::Corrupt)
    }

    /// Reads one byte, such as the variant of an enum.
    pub fn tag(&mut self) -> Result<u8, StateError> {
        Ok(self.array::<1>()?[0])
    }

    /// Reads the length of a list, for one that holds `current` items now: the same length, or if
    /// it is empty, any that the bytes left could hold.
    pub fn read_len(&mut self, current: usize) -> Result<usize, StateError> {
        let len = u32::from_le_bytes(self.array()?) as usize;
        // A buffer of another size is another core's.
        match current {
            0 if len <= self.bytes.len().max(GROWN_AT_ONCE) => Ok(len),
            0 => Err(StateError::Corrupt),
            _ if len == current => Ok(len),
            _ => Err(StateError::Incompatible),
        }
    }
}

/// How a value was written, parsed from what [`Snapshot::layout`] spelled.
#[derive(Debug, PartialEq)]
#[non_exhaustive]
pub enum Layout {
    /// A number or a `bool`, by the name of its type. A core's own name for a value of its own is
    /// one too, but a field of it cannot be passed over once dropped, as its size is not known.
    Plain(String),
    /// A `bool`, then the value if there is one.
    Option(Box<Layout>),
    /// Two values, one after the other.
    Pair(Box<Layout>, Box<Layout>),
    /// As many values as the layout says.
    Array(Box<Layout>, usize),
    /// A `u32` count, then as many values.
    List(Box<Layout>),
    /// Named fields, in the order written.
    Struct(Vec<(String, Layout)>),
    /// One byte, an index into these variants.
    Enum(Vec<String>),
}

impl Layout {
    /// Parses a layout as [`Snapshot::layout`] spells it; `None` if it is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let mut rest = text;
        let layout = Self::take(&mut rest, MAX_LAYOUT_DEPTH)?;
        (rest.is_empty() && text.len() <= MAX_LAYOUT_LEN).then_some(layout)
    }

    fn take(rest: &mut &str, depth: usize) -> Option<Self> {
        let depth = depth.checked_sub(1)?;
        let eat = |rest: &mut &str, token: &str| {
            let after = rest.strip_prefix(token)?;
            *rest = after;
            Some(())
        };
        if eat(rest, "(").is_some() {
            let first = Self::take(rest, depth)?;
            eat(rest, ",")?;
            let second = Self::take(rest, depth)?;
            eat(rest, ")")?;
            return Some(Self::Pair(first.into(), second.into()));
        }
        if eat(rest, "[").is_some() {
            let item = Self::take(rest, depth)?;
            eat(rest, ";")?;
            let len = Self::name(rest).parse().ok()?;
            eat(rest, "]")?;
            return Some(Self::Array(item.into(), len));
        }
        let name = Self::name(rest);
        if name.is_empty() {
            return None;
        }
        if eat(rest, "<").is_some() {
            let item = Self::take(rest, depth)?;
            eat(rest, ">")?;
            return match name {
                "Option" => Some(Self::Option(item.into())),
                "Vec" | "VecDeque" => Some(Self::List(item.into())),
                _ => None,
            };
        }
        if eat(rest, "{").is_some() {
            let mut fields = Vec::new();
            while eat(rest, "}").is_none() {
                let field = Self::name(rest).to_owned();
                eat(rest, ":")?;
                fields.push((field, Self::take(rest, depth)?));
                eat(rest, ",")?;
            }
            return Some(Self::Struct(fields));
        }
        if eat(rest, "(").is_some() {
            let mut variants = Vec::new();
            while eat(rest, ")").is_none() {
                variants.push(Self::name(rest).to_owned());
                eat(rest, "|")?;
            }
            return Some(Self::Enum(variants));
        }
        Some(Self::Plain(name.to_owned()))
    }

    fn name<'a>(rest: &mut &'a str) -> &'a str {
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        *rest = after;
        name
    }

    /// Passes over a value the core no longer has a place for.
    pub fn skip(&self, r: &mut Reader) -> Result<(), StateError> {
        let before = r.bytes.len();
        match self {
            Self::Plain(name) => {
                let size = Self::size(name).ok_or(StateError::Incompatible)?;
                r.take(size)?;
            }
            Self::Option(item) => {
                let mut some = false;
                some.load_from(r, &Self::Plain("bool".into()))?;
                if some {
                    item.skip(r)?;
                }
            }
            Self::Pair(first, second) => {
                first.skip(r)?;
                second.skip(r)?;
            }
            Self::Array(item, len) => item.skip_items(r, *len)?,
            Self::List(item) => {
                let len = u32::from_le_bytes(r.array()?);
                item.skip_items(r, len as usize)?;
            }
            Self::Struct(fields) => fields.iter().try_for_each(|(_, field)| field.skip(r))?,
            Self::Enum(_) => {
                r.take(1)?;
            }
        }
        if r.bytes.len() == before {
            r.empty_skips = r.empty_skips.checked_sub(1).ok_or(StateError::Corrupt)?;
        }
        Ok(())
    }

    fn skip_items(&self, r: &mut Reader, len: usize) -> Result<(), StateError> {
        if len == 0 {
            return Ok(());
        }
        // At once, as a console's whole RAM may be one.
        if let Self::Plain(name) = self {
            let size = Self::size(name).ok_or(StateError::Incompatible)?;
            let all = size.checked_mul(len).ok_or(StateError::Corrupt)?;
            return r.take(all).map(|_| ());
        }
        (0..len).try_for_each(|_| self.skip(r))
    }

    fn size(name: &str) -> Option<usize> {
        Some(match name {
            "u8" | "i8" | "bool" => 1,
            "u16" | "i16" => 2,
            "u32" | "i32" | "f32" => 4,
            "u64" | "i64" | "f64" | "usize" => 8,
            "u128" => 16,
            _ => return None,
        })
    }
}

/// A part of the machine as a state holds it. `load_from` writes over a machine built for the
/// state's model and cartridge, so what a part takes from those is left out of its fields.
pub trait Snapshot {
    /// Spells the layout `save_to` writes, which goes into the state. One written by hand is best
    /// made of the layouts of other values, as [`Layout::Plain`] says why.
    fn layout(out: &mut String);
    /// Adds the value to the end of `out`.
    fn save_to(&self, out: &mut Vec<u8>);
    /// Reads a value written as `from`.
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError>;
    /// Writes `items` one after another, as an array or a list does.
    fn save_items(items: &[Self], out: &mut Vec<u8>)
    where
        Self: Sized,
    {
        items.iter().for_each(|item| item.save_to(out));
    }
    /// Reads `items` each written as `from`.
    fn load_items(items: &mut [Self], r: &mut Reader, from: &Layout) -> Result<(), StateError>
    where
        Self: Sized,
    {
        items
            .iter_mut()
            .try_for_each(|item| item.load_from(r, from))
    }
}

macro_rules! primitive {
    ($($ty:ty),*) => {$(
        impl Snapshot for $ty {
            fn layout(out: &mut String) {
                out.push_str(stringify!($ty));
            }
            fn save_to(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
                if !matches!(from, Layout::Plain(name) if name == stringify!($ty)) {
                    return Err(StateError::Incompatible);
                }
                *self = <$ty>::from_le_bytes(r.array()?);
                Ok(())
            }
            fn save_items(items: &[Self], out: &mut Vec<u8>) {
                let start = out.len();
                out.resize(start + size_of_val(items), 0);
                let places = out[start..].chunks_exact_mut(size_of::<$ty>());
                for (place, item) in places.zip(items) {
                    place.copy_from_slice(&item.to_le_bytes());
                }
            }
            fn load_items(
                items: &mut [Self],
                r: &mut Reader,
                from: &Layout,
            ) -> Result<(), StateError> {
                if items.is_empty() {
                    return Ok(());
                }
                if !matches!(from, Layout::Plain(name) if name == stringify!($ty)) {
                    return Err(StateError::Incompatible);
                }
                let bytes = r.take(size_of_val(items))?.chunks_exact(size_of::<$ty>());
                for (item, bytes) in items.iter_mut().zip(bytes) {
                    *item = <$ty>::from_le_bytes(bytes.try_into().unwrap());
                }
                Ok(())
            }
        }
    )*};
}
primitive!(u16, u32, u64, u128, i8, i16, i32, i64, f32, f64);

impl Snapshot for u8 {
    fn layout(out: &mut String) {
        out.push_str("u8");
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        out.push(*self);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        Self::load_items(std::slice::from_mut(self), r, from)
    }
    fn save_items(items: &[Self], out: &mut Vec<u8>) {
        out.extend_from_slice(items);
    }
    fn load_items(items: &mut [Self], r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        if items.is_empty() {
            return Ok(());
        }
        if !matches!(from, Layout::Plain(name) if name == "u8") {
            return Err(StateError::Incompatible);
        }
        items.copy_from_slice(r.take(items.len())?);
        Ok(())
    }
}

impl Snapshot for usize {
    fn layout(out: &mut String) {
        out.push_str("usize");
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (*self as u64).save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        if !matches!(from, Layout::Plain(name) if name == "usize") {
            return Err(StateError::Incompatible);
        }
        let value = u64::from_le_bytes(r.array()?);
        *self = usize::try_from(value).map_err(|_| StateError::Corrupt)?;
        Ok(())
    }
}

impl Snapshot for bool {
    fn layout(out: &mut String) {
        out.push_str("bool");
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        if !matches!(from, Layout::Plain(name) if name == "bool") {
            return Err(StateError::Incompatible);
        }
        *self = match r.array::<1>()? {
            [0] => false,
            [1] => true,
            _ => return Err(StateError::Corrupt),
        };
        Ok(())
    }
}

impl<T: Snapshot + Default> Snapshot for Option<T> {
    fn layout(out: &mut String) {
        out.push_str("Option<");
        T::layout(out);
        out.push('>');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        self.is_some().save_to(out);
        if let Some(value) = self {
            value.save_to(out);
        }
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::Option(item) = from else {
            return Err(StateError::Incompatible);
        };
        let mut some = false;
        some.load_from(r, &Layout::Plain("bool".into()))?;
        *self = if some {
            let mut value = self.take().unwrap_or_default();
            value.load_from(r, item)?;
            Some(value)
        } else {
            None
        };
        Ok(())
    }
}

impl<T: Snapshot> Snapshot for Box<T> {
    fn layout(out: &mut String) {
        T::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (**self).save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        (**self).load_from(r, from)
    }
}

/// A value kept up to date only when it is saved, like a position the core works out from
/// others while it runs.
impl<T: Snapshot + Copy> Snapshot for std::cell::Cell<T> {
    fn layout(out: &mut String) {
        T::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        self.get().save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        self.get_mut().load_from(r, from)
    }
}

impl<T: Snapshot> Snapshot for &mut T {
    fn layout(out: &mut String) {
        T::layout(out);
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (**self).save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        (**self).load_from(r, from)
    }
}

impl<A: Snapshot, B: Snapshot> Snapshot for (A, B) {
    fn layout(out: &mut String) {
        out.push('(');
        A::layout(out);
        out.push(',');
        B::layout(out);
        out.push(')');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        self.0.save_to(out);
        self.1.save_to(out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::Pair(first, second) = from else {
            return Err(StateError::Incompatible);
        };
        self.0.load_from(r, first)?;
        self.1.load_from(r, second)
    }
}

impl<T: Snapshot, const N: usize> Snapshot for [T; N] {
    fn layout(out: &mut String) {
        out.push('[');
        T::layout(out);
        out.push_str(&format!(";{N}]"));
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        T::save_items(self, out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        match from {
            Layout::Array(item, len) if *len == N => T::load_items(self, r, item),
            _ => Err(StateError::Incompatible),
        }
    }
}

/// A buffer the fresh machine already holds keeps its length; one it starts empty may grow.
impl<T: Snapshot + Default> Snapshot for Vec<T> {
    fn layout(out: &mut String) {
        out.push_str("Vec<");
        T::layout(out);
        out.push('>');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (self.len() as u32).save_to(out);
        T::save_items(self, out);
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::List(item) = from else {
            return Err(StateError::Incompatible);
        };
        let len = r.read_len(self.len())?;
        if !self.is_empty() {
            return T::load_items(self, r, item);
        }
        let before = r.bytes.len();
        while self.len() < len {
            let start = self.len();
            self.resize_with(len.min(start + GROWN_AT_ONCE), T::default);
            T::load_items(&mut self[start..], r, item)?;
            r.paid_for(self.len(), before)?;
        }
        Ok(())
    }
}

impl<T: Snapshot + Default> Snapshot for VecDeque<T> {
    fn layout(out: &mut String) {
        out.push_str("VecDeque<");
        T::layout(out);
        out.push('>');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (self.len() as u32).save_to(out);
        self.iter().for_each(|item| item.save_to(out));
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::List(item) = from else {
            return Err(StateError::Incompatible);
        };
        let len = r.read_len(self.len())?;
        if !self.is_empty() {
            return self.iter_mut().try_for_each(|own| own.load_from(r, item));
        }
        let before = r.bytes.len();
        for _ in 0..len {
            let mut own = T::default();
            own.load_from(r, item)?;
            self.push_back(own);
            r.paid_for(self.len(), before)?;
        }
        Ok(())
    }
}

/// Implements [`Snapshot`] for a struct from all its fields, each with its type, then the ones
/// a state leaves out after `skip`.
#[macro_export]
macro_rules! snapshot {
    ($ty:ident { $($field:ident: $fty:ty),* $(,)? } $(skip { $($(#[$m:meta])* $skip:ident),* $(,)? })?) => {
        impl $crate::Snapshot for $ty {
            fn layout(out: &mut String) {
                out.push_str(concat!(stringify!($ty), "{"));
                $(
                    out.push_str(concat!(stringify!($field), ":"));
                    <$fty as $crate::Snapshot>::layout(out);
                    out.push(',');
                )*
                out.push('}');
            }
            fn save_to(&self, out: &mut Vec<u8>) {
                let $ty { $($field,)* $($($(#[$m])* $skip: _,)*)? } = self;
                $(<$fty as $crate::Snapshot>::save_to($field, out);)*
            }
            fn load_from(
                &mut self,
                r: &mut $crate::Reader,
                from: &$crate::Layout,
            ) -> Result<(), $crate::StateError> {
                let $crate::Layout::Struct(fields) = from else {
                    return Err($crate::StateError::Incompatible);
                };
                let $ty { $($field,)* $($($(#[$m])* $skip: _,)*)? } = self;
                for (name, written) in fields {
                    match name.as_str() {
                        $(stringify!($field) => {
                            <$fty as $crate::Snapshot>::load_from($field, r, written)?
                        })*
                        _ => written.skip(r)?,
                    }
                }
                Ok(())
            }
        }
    };
}

/// Implements [`Snapshot`] for a fieldless enum, one byte per variant in the order given.
#[macro_export]
macro_rules! snapshot_enum {
    ($ty:ident { $($variant:ident),* $(,)? }) => {
        impl $crate::Snapshot for $ty {
            fn layout(out: &mut String) {
                out.push_str(concat!(stringify!($ty), "(", $(stringify!($variant), "|",)* ")"));
            }
            fn save_to(&self, out: &mut Vec<u8>) {
                let all = [$($ty::$variant),*];
                out.push(all.iter().position(|v| v == self).unwrap() as u8);
            }
            fn load_from(
                &mut self,
                r: &mut $crate::Reader,
                from: &$crate::Layout,
            ) -> Result<(), $crate::StateError> {
                let $crate::Layout::Enum(variants) = from else {
                    return Err($crate::StateError::Incompatible);
                };
                let written = variants
                    .get(r.tag()? as usize)
                    .ok_or($crate::StateError::Corrupt)?;
                *self = match written.as_str() {
                    $(stringify!($variant) => $ty::$variant,)*
                    _ => return Err($crate::StateError::Incompatible),
                };
                Ok(())
            }
        }
    };
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xCBF2_9CE4_8422_2325, |hash, &b| {
        (hash ^ b as u64).wrapping_mul(0x0100_0000_01B3)
    })
}

/// A hash (64-bit FNV-1a) to tell games apart by, not to prove what a file holds.
pub fn fingerprint(bytes: &[u8]) -> u64 {
    fnv1a(bytes)
}

/// Spells the layout of a `T`, for reading one alone with [`Layout::parse`] and a [`Reader`].
pub fn layout_of<T: Snapshot>() -> String {
    let mut layout = String::new();
    T::layout(&mut layout);
    layout
}

/// What a state says of itself, readable before the machine it holds is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Which model of the console was running, numbered by the core.
    pub model: u8,
    /// Which game was running, such as its [`fingerprint`]. For a game of several discs, the one
    /// that was in, or a number they share, as the core sees fit.
    pub game: u64,
}

/// What a machine is saved from: a reference to a value, or a pair of such parts, which can be
/// pairs again. It loads into the same shape of `&mut` references.
pub trait Parts {
    /// Spells the layout of the parts.
    fn spell(out: &mut String);
    /// Adds the parts to the end of `out`.
    fn write(&self, out: &mut Vec<u8>);
}

impl<T: Snapshot> Parts for &T {
    fn spell(out: &mut String) {
        T::layout(out);
    }
    fn write(&self, out: &mut Vec<u8>) {
        self.save_to(out);
    }
}

impl<A: Parts, B: Parts> Parts for (A, B) {
    fn spell(out: &mut String) {
        out.push('(');
        A::spell(out);
        out.push(',');
        B::spell(out);
        out.push(')');
    }
    fn write(&self, out: &mut Vec<u8>) {
        self.0.write(out);
        self.1.write(out);
    }
}

/// The states of one core, told from any other's by `magic`.
#[derive(Clone, Copy, Debug)]
pub struct Format {
    magic: [u8; 8],
    version: u16,
}

impl Format {
    /// The `version` is bumped by hand when a field keeps its name and type but changes what it
    /// means, and a state of another is refused.
    pub const fn new(magic: [u8; 8], version: u16) -> Self {
        Self { magic, version }
    }

    /// Empties `out` and writes a state of `machine` in it. A `sealed` one carries a checksum
    /// against damage; one that never leaves memory can do without, which saves most of the time.
    ///
    /// # Panics
    ///
    /// In a debug build, if the layout is one that [`Format::open`] would refuse: over 64 KiB,
    /// nested over 32 deep, or misspelled by a [`Snapshot`] written by hand.
    pub fn save(&self, out: &mut Vec<u8>, header: Header, sealed: bool, machine: impl Parts) {
        fn spelled<P: Parts>(_: &P) -> String {
            let mut layout = String::new();
            P::spell(&mut layout);
            layout
        }
        let layout = spelled(&machine);
        debug_assert!(
            Layout::parse(&layout).is_some(),
            "a state of this layout would not open: {layout}"
        );
        out.clear();
        out.extend_from_slice(&self.magic);
        self.version.save_to(out);
        header.model.save_to(out);
        header.game.save_to(out);
        (layout.len() as u32).save_to(out);
        out.extend_from_slice(layout.as_bytes());
        machine.write(out);
        let sum = if sealed { fnv1a(out) } else { 0 };
        sum.save_to(out);
    }

    /// Checks the frame of a state, saved as `sealed` says, and reads what leads the machine. The
    /// model and the game are the core's to compare, before it calls [`State::load`].
    pub fn open<'a>(&self, state: &'a [u8], sealed: bool) -> Result<State<'a>, StateError> {
        if state.len() < self.magic.len() + 8 || !state.starts_with(&self.magic) {
            return Err(StateError::NotAState);
        }
        let (body, sum) = state.split_at(state.len() - 8);
        if sealed && fnv1a(body).to_le_bytes() != sum {
            return Err(StateError::Corrupt);
        }
        let mut machine = Reader::new(body);
        machine.take(self.magic.len())?;
        let version = u16::from_le_bytes(machine.array()?);
        let model = machine.tag()?;
        let game = u64::from_le_bytes(machine.array()?);
        let len = u32::from_le_bytes(machine.array()?);
        let spelled =
            std::str::from_utf8(machine.take(len as usize)?).map_err(|_| StateError::Corrupt)?;
        if version != self.version {
            return Err(StateError::Incompatible);
        }
        let layout = Layout::parse(spelled).ok_or(StateError::Incompatible)?;
        Ok(State {
            header: Header { model, game },
            spelled,
            layout,
            machine,
        })
    }
}

/// A state whose frame is sound, with the machine in it still to read.
pub struct State<'a> {
    header: Header,
    spelled: &'a str,
    layout: Layout,
    machine: Reader<'a>,
}

impl<'a> State<'a> {
    /// The model and the game the state was taken of.
    pub fn header(&self) -> Header {
        self.header
    }

    /// The layout the state was written with, as [`Snapshot::layout`] spelled it.
    pub fn layout(&self) -> &'a str {
        self.spelled
    }

    /// Reads the machine, to the last byte, over `machine`: a fresh one, as one that fails is
    /// left half read.
    pub fn load(mut self, mut machine: impl Snapshot) -> Result<(), StateError> {
        machine.load_from(&mut self.machine, &self.layout)?;
        self.machine.end()
    }
}

// The README's example, run as a test.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum Old {
        #[default]
        Idle,
        Busy,
        Gone,
    }
    snapshot_enum!(Old { Idle, Busy, Gone });

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum New {
        Added,
        Busy,
        #[default]
        Idle,
    }
    snapshot_enum!(New { Added, Busy, Idle });

    #[derive(Default)]
    struct OldInner {
        dropped: Vec<u16>,
        kept: u8,
    }
    snapshot!(OldInner { dropped: Vec<u16>, kept: u8 });

    #[derive(Debug, Default, PartialEq)]
    struct NewInner {
        kept: u8,
        gained: u32,
    }
    snapshot!(NewInner {
        kept: u8,
        gained: u32
    });

    #[derive(Default)]
    struct OldPart {
        first: u16,
        dropped: Option<(u16, [u8; 3])>,
        mode: Old,
        inner: OldInner,
        last: bool,
    }
    snapshot!(OldPart {
        first: u16,
        dropped: Option<(u16, [u8; 3])>,
        mode: Old,
        inner: OldInner,
        last: bool,
    });

    #[derive(Debug, PartialEq)]
    struct NewPart {
        last: bool,
        gained: i32,
        inner: Box<NewInner>,
        mode: New,
        first: u16,
    }
    snapshot!(NewPart {
        last: bool,
        gained: i32,
        inner: Box<NewInner>,
        mode: New,
        first: u16,
    });

    fn fresh() -> NewPart {
        NewPart {
            last: false,
            gained: -7,
            inner: Box::new(NewInner { kept: 0, gained: 9 }),
            mode: New::Added,
            first: 0,
        }
    }

    fn read<T: Snapshot, U: Snapshot>(written: &T, into: &mut U) -> Result<(), StateError> {
        let mut bytes = Vec::new();
        written.save_to(&mut bytes);
        let layout = Layout::parse(&layout_of::<T>()).unwrap();
        let mut r = Reader::new(&bytes);
        into.load_from(&mut r, &layout)?;
        r.end()
    }

    fn old(mode: Old) -> OldPart {
        OldPart {
            first: 0x1234,
            dropped: Some((5, [1, 2, 3])),
            mode,
            inner: OldInner {
                dropped: vec![7; 4],
                kept: 0x56,
            },
            last: true,
        }
    }

    #[test]
    fn fields_are_read_by_name_whatever_was_dropped_gained_or_moved() {
        let mut part = fresh();
        read(&old(Old::Busy), &mut part).unwrap();
        let expected = NewPart {
            last: true,
            gained: -7,
            inner: Box::new(NewInner {
                kept: 0x56,
                gained: 9,
            }),
            mode: New::Busy,
            first: 0x1234,
        };
        assert_eq!(part, expected);
        read(&old(Old::Idle), &mut part).unwrap();
        assert_eq!(part.mode, New::Idle);
    }

    #[test]
    fn every_primitive_can_be_passed_over() {
        let mut bytes = Vec::new();
        (-1i8, (u128::MAX, 2u8)).save_to(&mut bytes);
        let layout = Layout::parse(&layout_of::<(i8, (u128, u8))>()).unwrap();
        let mut r = Reader::new(&bytes);
        layout.skip(&mut r).unwrap();
        r.end().unwrap();
    }

    #[test]
    fn a_value_the_core_cannot_hold_any_more_is_refused() {
        assert_eq!(
            read(&old(Old::Gone), &mut fresh()),
            Err(StateError::Incompatible)
        );
        assert_eq!(read(&7u16, &mut 0u8), Err(StateError::Incompatible));
        assert_eq!(
            read(&[0u8; 3], &mut [0u8; 4]),
            Err(StateError::Incompatible)
        );
        assert_eq!(read(&Some(1u8), &mut 0u8), Err(StateError::Incompatible));
    }

    #[test]
    fn every_layout_the_core_spells_parses_and_others_do_not() {
        assert!(Layout::parse(&layout_of::<(OldPart, (NewPart, Vec<Option<Old>>))>()).is_some());
        for text in [
            "",
            "u8,",
            "Vec<u8",
            "Part{a:u8}",
            "[u8;x]",
            "Map<u8>",
            "(u8)",
        ] {
            assert_eq!(Layout::parse(text), None, "{text}");
        }
    }

    #[test]
    fn counts_of_values_without_a_size_are_not_walked_for_ever() {
        let layout = Layout::parse("[[[[Empty{};999];999];999];999]").unwrap();
        assert_eq!(
            layout.skip(&mut Reader::new(&[0; 8])),
            Err(StateError::Corrupt)
        );
        let layout = Layout::parse("Vec<Empty{}>").unwrap();
        assert_eq!(
            layout.skip(&mut Reader::new(&[0xFF; 8])),
            Err(StateError::Corrupt)
        );
    }

    #[test]
    fn a_layout_nested_beyond_any_the_core_spells_is_refused() {
        let deep = format!("{}u8{}", "Option<".repeat(20_000), ">".repeat(20_000));
        assert_eq!(Layout::parse(&deep), None);
        let wide = format!("P{{{}}}", "a:u8,".repeat(MAX_LAYOUT_LEN / 5));
        assert_eq!(Layout::parse(&wide), None);
    }

    const FORMAT: Format = Format::new(*b"A CORE'S", 3);
    const HEADER: Header = Header { model: 2, game: 7 };

    #[test]
    fn a_state_of_several_parts_comes_back_whole() {
        let mut out = vec![1, 2, 3];
        FORMAT.save(&mut out, HEADER, true, (&5u16, (&old(Old::Busy), &-1i64)));
        let state = FORMAT.open(&out, true).unwrap();
        assert_eq!(state.header(), HEADER);
        assert_eq!(state.layout(), layout_of::<(u16, (OldPart, i64))>());
        let (mut first, mut part, mut last) = (0u16, fresh(), 0i64);
        state.load((&mut first, (&mut part, &mut last))).unwrap();
        assert_eq!((first, part.first, last), (5, 0x1234, -1));
    }

    #[test]
    fn a_state_that_is_not_as_it_was_written_is_refused() {
        let mut out = Vec::new();
        FORMAT.save(&mut out, HEADER, true, &5u16);
        let open = |format: Format, state: &[u8], sealed| {
            format.open(state, sealed).map(|state| state.header())
        };
        assert_eq!(open(FORMAT, &out[..15], true), Err(StateError::NotAState));
        let other = Format::new(*b"ANOTHER'", 3);
        assert_eq!(open(other, &out, true), Err(StateError::NotAState));
        let newer = Format::new(*b"A CORE'S", 4);
        assert_eq!(open(newer, &out, true), Err(StateError::Incompatible));
        for at in 8..out.len() {
            out[at] ^= 1;
            assert_eq!(open(FORMAT, &out, true), Err(StateError::Corrupt), "{at}");
            out[at] ^= 1;
        }
        FORMAT.save(&mut out, HEADER, false, &5u16);
        assert_eq!(open(FORMAT, &out, true), Err(StateError::Corrupt));
        assert_eq!(open(FORMAT, &out, false), Ok(HEADER));
        out.insert(out.len() - 8, 0);
        let state = FORMAT.open(&out, false).unwrap();
        assert_eq!(state.load(&mut 0u16), Err(StateError::Corrupt));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "would not open")]
    fn a_layout_too_deep_to_open_is_not_saved() {
        #[derive(Default)]
        struct Deep;
        impl Snapshot for Deep {
            fn layout(out: &mut String) {
                *out += &format!("{}u8{}", "Vec<".repeat(40), ">".repeat(40));
            }
            fn save_to(&self, _: &mut Vec<u8>) {}
            fn load_from(&mut self, _: &mut Reader, _: &Layout) -> Result<(), StateError> {
                Ok(())
            }
        }
        FORMAT.save(&mut Vec::new(), HEADER, true, &Deep);
    }

    #[test]
    fn a_long_list_of_small_values_can_be_dropped() {
        #[derive(Clone, Default)]
        struct Within {
            value: u8,
        }
        snapshot!(Within { value: u8 });
        #[derive(Clone, Default)]
        struct Around {
            within: Within,
            mode: Option<Old>,
        }
        snapshot!(Around { within: Within, mode: Option<Old> });
        struct Before {
            dropped: Vec<Around>,
            kept: u8,
        }
        snapshot!(Before { dropped: Vec<Around>, kept: u8 });
        let before = Before {
            dropped: vec![Around::default(); 100_000],
            kept: 5,
        };
        let mut after = NewInner { kept: 0, gained: 0 };
        read(&before, &mut after).unwrap();
        assert_eq!(after.kept, 5);
    }

    #[test]
    fn lists_grow_as_far_as_the_state_has_bytes() {
        let long: Vec<u32> = (0..100_000).collect();
        let mut grown = Vec::<u32>::new();
        read(&long, &mut grown).unwrap();
        assert!(grown == long);
        let mut queue = VecDeque::<u32>::new();
        read(&VecDeque::from(long), &mut queue).unwrap();
        assert!(queue == grown);

        let mut damaged = Vec::new();
        u32::MAX.save_to(&mut damaged);
        damaged.extend([0; 5000]);
        let layout = Layout::parse("Vec<u8>").unwrap();
        let read = Vec::<u8>::new().load_from(&mut Reader::new(&damaged), &layout);
        assert_eq!(read, Err(StateError::Corrupt));

        // Items said to take no bytes are not made without end.
        let mut damaged = Vec::new();
        5000u32.save_to(&mut damaged);
        damaged.extend([0; 5000]);
        let layout = Layout::parse("Vec<NewInner{}>").unwrap();
        let read = Vec::<NewInner>::new().load_from(&mut Reader::new(&damaged), &layout);
        assert_eq!(read, Err(StateError::Corrupt));
        let read = VecDeque::<NewInner>::new().load_from(&mut Reader::new(&damaged), &layout);
        assert_eq!(read, Err(StateError::Corrupt));
    }

    #[test]
    fn an_empty_list_of_a_core_s_own_values_can_be_dropped() {
        let layout = Layout::parse("Vec<Own>").unwrap();
        layout.skip(&mut Reader::new(&[0; 4])).unwrap();
        let one = layout.skip(&mut Reader::new(&[1, 0, 0, 0, 5]));
        assert_eq!(one, Err(StateError::Incompatible));
    }

    #[test]
    fn floats_keep_their_bits() {
        let nan = f32::from_bits(0x7FA0_1234);
        let mut loaded = ([0f32; 2], 0f64);
        read(&([nan, -0.0], f64::MIN_POSITIVE), &mut loaded).unwrap();
        assert_eq!(loaded.0.map(f32::to_bits), [0x7FA0_1234, 0x8000_0000]);
        assert_eq!(loaded.1, f64::MIN_POSITIVE);
        let mut r = Reader::new(&[0; 12]);
        Layout::parse("(f32,f64)").unwrap().skip(&mut r).unwrap();
        r.end().unwrap();
    }
}
