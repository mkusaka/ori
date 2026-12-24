//! Command line option parsing. Ported from parse-options.c.
//!
//! An option table is a slice of [`Opt`] built by constructors named after
//! the `OPT_*` macros. Where C stores through a `void *value`, an option
//! borrows a `&Cell<T>` (or `&RefCell<T>` for strings and lists), so several
//! options can share one variable and callbacks can observe the values set by
//! earlier options. `docs/PORTING.md` has a usage guide.

use crate::abspath::prefix_filename_except_for_dash;
use crate::gettext::gettext;
use crate::parse::{git_env_bool, git_parse_signed, git_parse_unsigned};
use crate::precompose_utf8::precompose_argv_prefix;
use crate::stdio;
use crate::usage::{b, bug_fmt, bug_if_bug, bug_report_fmt, errno, set_errno};
use crate::utf8::utf8_strwidth;
use crate::wrapper::is_missing_file;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fmt;
use std::panic::Location;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use crate::parse_options_cb::*;

// enum parse_opt_flags: passed to parse_options().
pub const PARSE_OPT_KEEP_DASHDASH: u32 = 1 << 0;
pub const PARSE_OPT_STOP_AT_NON_OPTION: u32 = 1 << 1;
pub const PARSE_OPT_KEEP_ARGV0: u32 = 1 << 2;
pub const PARSE_OPT_KEEP_UNKNOWN_OPT: u32 = 1 << 3;
pub const PARSE_OPT_NO_INTERNAL_HELP: u32 = 1 << 4;
pub const PARSE_OPT_ONE_SHOT: u32 = 1 << 5;
pub const PARSE_OPT_SHELL_EVAL: u32 = 1 << 6;
pub const PARSE_OPT_SUBCOMMAND_OPTIONAL: u32 = 1 << 7;

// enum parse_opt_option_flags: set on one option with Opt::flags().
/// The argument is optional; the default comes from [`Opt::defval`].
pub const PARSE_OPT_OPTARG: u32 = 1 << 0;
pub const PARSE_OPT_NOARG: u32 = 1 << 1;
/// Rejects `--no-<option>`.
pub const PARSE_OPT_NONEG: u32 = 1 << 2;
/// Shown by `--help-all` only.
pub const PARSE_OPT_HIDDEN: u32 = 1 << 3;
/// The default is used when the option comes last without an argument.
pub const PARSE_OPT_LASTARG_DEFAULT: u32 = 1 << 4;
/// A short option that is given without a dash.
pub const PARSE_OPT_NODASH: u32 = 1 << 5;
/// `argh` is printed without enclosing it in brackets.
pub const PARSE_OPT_LITERAL_ARGHELP: u32 = 1 << 6;
pub const PARSE_OPT_FROM_ALIAS: u32 = 1 << 7;
/// Reported by [`early_scan_options`].
pub const PARSE_OPT_EARLY: u32 = 1 << 8;
pub const PARSE_OPT_NOCOMPLETE: u32 = 1 << 9;
pub const PARSE_OPT_COMP_ARG: u32 = 1 << 10;
/// Set through [`Opt::cmdmode`], which also names the variable to watch.
pub const PARSE_OPT_CMDMODE: u32 = 1 << 11;

/// `enum parse_opt_result`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseOptResult {
    Complete,
    HelpError,
    Help,
    Error,
    Done,
    NonOption,
    Subcommand,
    Unknown,
}

/// An integer variable of a known width that options store into.
///
/// Values pass through `i64` like C's `intmax_t`, and unsigned variables are
/// read as the signed type of the same width, as in C.
pub trait OptInt: Copy + PartialEq {
    const BITS: u32;
    fn to_i64(self) -> i64;
    fn from_i64(v: i64) -> Self;
}

/// Types accepted by [`opt_integer`].
pub trait SignedOptInt: OptInt {}
/// Types accepted by [`opt_unsigned`].
pub trait UnsignedOptInt: OptInt {}

macro_rules! opt_int {
    ($marker:ident: $($t:ty as $signed:ty),*) => {$(
        impl OptInt for $t {
            const BITS: u32 = <$t>::BITS;
            fn to_i64(self) -> i64 {
                self as $signed as i64
            }
            fn from_i64(v: i64) -> $t {
                v as $t
            }
        }
        impl $marker for $t {}
    )*};
}
opt_int!(SignedOptInt: i8 as i8, i16 as i16, i32 as i32, i64 as i64, isize as isize);
opt_int!(UnsignedOptInt: u8 as i8, u16 as i16, u32 as i32, u64 as i64, usize as isize);

impl OptInt for bool {
    const BITS: u32 = 8;
    fn to_i64(self) -> i64 {
        self.into()
    }
    fn from_i64(v: i64) -> bool {
        v != 0
    }
}

/// A tri-state `int` that starts out as -1, meaning "not given".
impl OptInt for Option<bool> {
    const BITS: u32 = 32;
    fn to_i64(self) -> i64 {
        self.map_or(-1, i64::from)
    }
    fn from_i64(v: i64) -> Option<bool> {
        (v >= 0).then_some(v != 0)
    }
}

/// A variable of integer options: a `&Cell`, or a [`Field`] of a structure.
pub trait IntVar {
    type Int: OptInt;
    fn read(&self) -> Self::Int;
    fn write(&self, v: Self::Int);
}

impl<T: OptInt> IntVar for Cell<T> {
    type Int = T;
    fn read(&self) -> T {
        self.get()
    }
    fn write(&self, v: T) {
        self.set(v);
    }
}

impl<V: IntVar> IntVar for &V {
    type Int = V::Int;
    fn read(&self) -> V::Int {
        (**self).read()
    }
    fn write(&self, v: V::Int) {
        (**self).write(v);
    }
}

/// A field of a structure behind a `RefCell`. Callbacks can modify the rest of
/// the structure between two uses.
pub struct Field<'a, S, T> {
    pub owner: &'a RefCell<S>,
    pub get: fn(&mut S) -> &mut T,
}

impl<S, T: OptInt> IntVar for Field<'_, S, T> {
    type Int = T;
    fn read(&self) -> T {
        *(self.get)(&mut self.owner.borrow_mut())
    }
    fn write(&self, v: T) {
        *(self.get)(&mut self.owner.borrow_mut()) = v;
    }
}

/// Object-safe access to an [`IntVar`].
trait IntSlot {
    fn load(&self) -> i64;
    fn save(&self, v: i64);
    fn bits(&self) -> u32;
}

impl<V: IntVar> IntSlot for V {
    fn load(&self) -> i64 {
        self.read().to_i64()
    }
    fn save(&self, v: i64) {
        self.write(V::Int::from_i64(v));
    }
    fn bits(&self) -> u32 {
        V::Int::BITS
    }
}

/// A variable for strings and lists: a `RefCell<T>` that can be read while
/// the table is alive, or a `Cell<T>`, for instance from `Cell::from_mut`.
pub trait Slot<T> {
    fn store(&self, v: T);
    fn modify(&self, f: &mut dyn FnMut(&mut T));
}

impl<T: Default> Slot<T> for Cell<T> {
    fn store(&self, v: T) {
        self.set(v);
    }
    fn modify(&self, f: &mut dyn FnMut(&mut T)) {
        let mut v = self.take();
        f(&mut v);
        self.set(v);
    }
}

impl<T> Slot<T> for RefCell<T> {
    fn store(&self, v: T) {
        *self.borrow_mut() = v;
    }
    fn modify(&self, f: &mut dyn FnMut(&mut T)) {
        f(&mut self.borrow_mut());
    }
}

impl<T, V: Slot<T>> Slot<T> for &V {
    fn store(&self, v: T) {
        (**self).store(v);
    }
    fn modify(&self, f: &mut dyn FnMut(&mut T)) {
        (**self).modify(f);
    }
}

impl<S, T> Slot<T> for Field<'_, S, T> {
    fn store(&self, v: T) {
        *(self.get)(&mut self.owner.borrow_mut()) = v;
    }
    fn modify(&self, f: &mut dyn FnMut(&mut T)) {
        f((self.get)(&mut self.owner.borrow_mut()));
    }
}

/// `char *` that is NULL until an option sets it.
pub type OptString = Option<Vec<u8>>;

/// A variable watched for conflicting `OPT_CMDMODE()` options.
pub trait CmdmodeVar {
    #[doc(hidden)]
    fn watch<'b>(&'b self) -> Box<dyn CmdmodeWatch + 'b>;
    #[doc(hidden)]
    fn addr(&self) -> usize;
}

#[doc(hidden)]
pub trait CmdmodeWatch {
    fn changed(&self) -> bool;
    fn update(&mut self);
}

struct CellWatch<'b, T> {
    cell: &'b Cell<T>,
    last: T,
}

impl<T: Copy + PartialEq> CmdmodeWatch for CellWatch<'_, T> {
    fn changed(&self) -> bool {
        self.cell.get() != self.last
    }
    fn update(&mut self) {
        self.last = self.cell.get();
    }
}

fn addr_of<T>(cell: &Cell<T>) -> usize {
    std::ptr::from_ref(cell).addr()
}

impl<T: Copy + PartialEq> CmdmodeVar for Cell<T> {
    fn watch<'b>(&'b self) -> Box<dyn CmdmodeWatch + 'b> {
        Box::new(CellWatch { cell: self, last: self.get() })
    }
    fn addr(&self) -> usize {
        addr_of(self)
    }
}

/// `option->defval`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Defval<'a> {
    #[default]
    Unset,
    Int(i64),
    Str(&'a [u8]),
}

impl Defval<'_> {
    pub fn int(self) -> i64 {
        match self {
            Defval::Unset => 0,
            Defval::Int(v) => v,
            Defval::Str(s) => BUG!("string default '{}' used as an integer", b(s)),
        }
    }

    pub fn str(&self) -> Option<&[u8]> {
        match self {
            Defval::Unset | Defval::Int(0) => None,
            Defval::Str(s) => Some(s),
            Defval::Int(v) => BUG!("integer default {v} used as a string"),
        }
    }
}

impl From<i64> for Defval<'_> {
    fn from(v: i64) -> Self {
        Defval::Int(v)
    }
}
impl From<i32> for Defval<'_> {
    fn from(v: i32) -> Self {
        Defval::Int(v.into())
    }
}
impl<'a, T: AsRef<[u8]> + ?Sized> From<&'a T> for Defval<'a> {
    fn from(v: &'a T) -> Self {
        Defval::Str(v.as_ref())
    }
}

/// `parse_opt_cb`: `(opt, arg, unset)`; non-zero is an error.
type Callback<'a> = Rc<dyn Fn(&Opt<'_>, Option<&[u8]>, bool) -> i32 + 'a>;
/// `parse_opt_ll_cb`: `(ctx, opt, arg, unset)`.
type LlCallback<'a> = Rc<dyn Fn(&mut ParseOptCtx<'_>, &Opt<'_>, Option<&[u8]>, bool) -> ParseOptResult + 'a>;

/// `enum parse_opt_type` with the value each type stores into.
#[derive(Clone)]
enum Kind<'a> {
    Group,
    Number(Callback<'a>),
    Alias(&'a [u8]),
    Subcommand {
        select: Rc<dyn Fn() + 'a>,
        addr: usize,
    },
    Bit(Rc<dyn IntSlot + 'a>),
    Negbit(Rc<dyn IntSlot + 'a>),
    /// The second field holds the bits to clear.
    Bitop(Rc<dyn IntSlot + 'a>, i64),
    Countup(Rc<dyn IntSlot + 'a>),
    SetInt(Rc<dyn IntSlot + 'a>),
    /// OPTION_SET_INT for values that are not integers in Rust.
    SetValue(Rc<dyn Fn() + 'a>),
    String(Rc<dyn Slot<OptString> + 'a>),
    Integer(Rc<dyn IntSlot + 'a>),
    Unsigned(Rc<dyn IntSlot + 'a>),
    Callback(Callback<'a>),
    /// OPTION_CALLBACK with `ll_callback` set.
    CallbackLl(LlCallback<'a>),
    LowlevelCallback(LlCallback<'a>),
    Filename(Rc<dyn Slot<OptString> + 'a>),
}

/// `struct option`. The end of the slice replaces `OPT_END()`.
#[derive(Clone)]
pub struct Opt<'a> {
    kind: Kind<'a>,
    /// 0 if none.
    pub short_name: u8,
    /// The name without leading dashes, or the subcommand.
    pub long_name: Option<&'a [u8]>,
    pub argh: Option<&'a [u8]>,
    pub help: Option<Cow<'a, [u8]>>,
    pub flags: u32,
    pub defval: Defval<'a>,
    cmdmode: Option<&'a dyn CmdmodeVar>,
}

/// Anything usable as a name or help text: `&str`, `&[u8]`, `&Vec<u8>`...
pub trait Text: AsRef<[u8]> {}
impl<T: AsRef<[u8]> + ?Sized> Text for T {}

/// C passes NULL for absent names; an empty string stands for it here.
fn non_empty<T: Text + ?Sized>(s: &T) -> Option<&[u8]> {
    Some(s.as_ref()).filter(|s| !s.is_empty())
}

impl<'a> Opt<'a> {
    fn new(kind: Kind<'a>, s: u8, l: &'a (impl Text + ?Sized), h: &'a (impl Text + ?Sized), flags: u32) -> Self {
        Opt {
            kind,
            short_name: s,
            long_name: non_empty(l),
            argh: None,
            help: Some(Cow::Borrowed(h.as_ref())),
            flags,
            defval: Defval::Unset,
            cmdmode: None,
        }
    }

    /// Adds `PARSE_OPT_*` flags; replaces the `f` argument of `OPT_*_F()`.
    pub fn flags(mut self, flags: u32) -> Self {
        self.flags |= flags;
        self
    }

    /// Sets the default for PARSE_OPT_OPTARG and PARSE_OPT_LASTARG_DEFAULT,
    /// or a value for a callback.
    pub fn defval(mut self, defval: impl Into<Defval<'a>>) -> Self {
        self.defval = defval.into();
        self
    }

    /// Sets the placeholder shown for the argument.
    pub fn argh(mut self, argh: &'a (impl Text + ?Sized)) -> Self {
        self.argh = Some(argh.as_ref());
        self
    }

    /// Sets PARSE_OPT_CMDMODE: once an option changed `var`, no other option
    /// may change it again.
    pub fn cmdmode<T: Copy + PartialEq>(mut self, var: &'a Cell<T>) -> Self {
        self.flags |= PARSE_OPT_CMDMODE;
        self.cmdmode = Some(var);
        self
    }

    fn has(&self, flags: u32) -> bool {
        self.flags & flags != 0
    }

    fn help_text(&self) -> &[u8] {
        self.help.as_deref().unwrap_or(b"")
    }

    /// The long name for messages.
    pub fn long(&self) -> &[u8] {
        self.long_name.unwrap_or(b"(null)")
    }
}

// Option constructors: s(hort), l(ong), v(ariable), a(rgument help), h(elp).

pub fn opt_group<'a>(h: &'a (impl Text + ?Sized)) -> Opt<'a> {
    Opt::new(Kind::Group, 0, "", h, 0)
}

pub fn opt_hidden_group<'a>(h: &'a (impl Text + ?Sized)) -> Opt<'a> {
    opt_group(h).flags(PARSE_OPT_HIDDEN)
}

/// Sets the bits of `b`; the negated form clears them.
pub fn opt_bit<'a, V: IntVar + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: V,
    h: &'a (impl Text + ?Sized),
    b: V::Int,
) -> Opt<'a> {
    Opt::new(Kind::Bit(Rc::new(v)), s, l, h, PARSE_OPT_NOARG).defval(b.to_i64())
}

/// Clears the bits of `b`; the negated form sets them.
pub fn opt_negbit<'a, V: IntVar + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: V,
    h: &'a (impl Text + ?Sized),
    b: V::Int,
) -> Opt<'a> {
    Opt::new(Kind::Negbit(Rc::new(v)), s, l, h, PARSE_OPT_NOARG).defval(b.to_i64())
}

/// Clears the bits of `clear`, then sets those of `set`.
pub fn opt_bitop<'a, V: IntVar + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: V,
    h: &'a (impl Text + ?Sized),
    set: V::Int,
    clear: V::Int,
) -> Opt<'a> {
    let kind = Kind::Bitop(Rc::new(v), clear.to_i64());
    Opt::new(kind, s, l, h, PARSE_OPT_NOARG | PARSE_OPT_NONEG).defval(set.to_i64())
}

pub fn opt_countup<'a, V: IntVar + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: V,
    h: &'a (impl Text + ?Sized),
) -> Opt<'a> {
    Opt::new(Kind::Countup(Rc::new(v)), s, l, h, PARSE_OPT_NOARG)
}

/// Stores `i`; the negated form stores 0.
pub fn opt_set_int<'a, V: IntVar + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: V,
    h: &'a (impl Text + ?Sized),
    i: V::Int,
) -> Opt<'a> {
    Opt::new(Kind::SetInt(Rc::new(v)), s, l, h, PARSE_OPT_NOARG).defval(i.to_i64())
}

/// `OPT_SET_INT_F(..., PARSE_OPT_NONEG)` for a variable of any type, such as
/// an enum. It cannot be negated, because there is no 0 to store.
pub fn opt_set<'a, T: Copy + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: &'a Cell<T>,
    h: &'a (impl Text + ?Sized),
    val: T,
) -> Opt<'a> {
    let set = Rc::new(move || v.set(val));
    Opt::new(Kind::SetValue(set), s, l, h, PARSE_OPT_NOARG | PARSE_OPT_NONEG)
}

/// Stores 1; the negated form stores 0. Works for `bool`, integers and
/// `Option<bool>`.
pub fn opt_bool<'a, V: IntVar + 'a>(s: u8, l: &'a (impl Text + ?Sized), v: V, h: &'a (impl Text + ?Sized)) -> Opt<'a> {
    opt_set_int(s, l, v, h, V::Int::from_i64(1))
}

pub fn opt_hidden_bool<'a, V: IntVar + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: V,
    h: &'a (impl Text + ?Sized),
) -> Opt<'a> {
    opt_bool(s, l, v, h).flags(PARSE_OPT_HIDDEN)
}

/// Selects one of several mutually exclusive modes, of any `Copy` type.
pub fn opt_cmdmode<'a, T: Copy + PartialEq + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: &'a Cell<T>,
    h: &'a (impl Text + ?Sized),
    mode: T,
) -> Opt<'a> {
    opt_set(s, l, v, h, mode).cmdmode(v)
}

pub fn opt_integer<'a, V: IntVar<Int: SignedOptInt> + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: V,
    h: &'a (impl Text + ?Sized),
) -> Opt<'a> {
    Opt::new(Kind::Integer(Rc::new(v)), s, l, h, 0).argh("n")
}

pub fn opt_unsigned<'a, V: IntVar<Int: UnsignedOptInt> + 'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: V,
    h: &'a (impl Text + ?Sized),
) -> Opt<'a> {
    Opt::new(Kind::Unsigned(Rc::new(v)), s, l, h, PARSE_OPT_NONEG).argh("n")
}

pub fn opt_string<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: impl Slot<OptString> + 'a,
    a: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
) -> Opt<'a> {
    let mut opt = Opt::new(Kind::String(Rc::new(v)), s, l, h, 0);
    opt.argh = non_empty(a);
    opt
}

/// Stores the path relative to the top level; `:(optional)` is honoured.
pub fn opt_filename<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    v: impl Slot<OptString> + 'a,
    h: &'a (impl Text + ?Sized),
) -> Opt<'a> {
    Opt::new(Kind::Filename(Rc::new(v)), s, l, h, 0).argh("file")
}

/// The callback captures the variables that C passes as `opt->value`.
pub fn opt_callback<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    a: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
    cb: impl Fn(&Opt<'_>, Option<&[u8]>, bool) -> i32 + 'a,
) -> Opt<'a> {
    let mut opt = Opt::new(Kind::Callback(Rc::new(cb)), s, l, h, 0);
    opt.argh = non_empty(a);
    opt
}

/// OPTION_CALLBACK with an `ll_callback`: the argument is parsed as usual.
pub fn opt_callback_ll<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    a: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
    cb: impl Fn(&mut ParseOptCtx<'_>, &Opt<'_>, Option<&[u8]>, bool) -> ParseOptResult + 'a,
) -> Opt<'a> {
    let mut opt = Opt::new(Kind::CallbackLl(Rc::new(cb)), s, l, h, 0);
    opt.argh = non_empty(a);
    opt
}

/// OPTION_LOWLEVEL_CALLBACK: the callback consumes arguments from `ctx`.
pub fn opt_lowlevel_callback<'a>(
    s: u8,
    l: &'a (impl Text + ?Sized),
    a: &'a (impl Text + ?Sized),
    h: &'a (impl Text + ?Sized),
    cb: impl Fn(&mut ParseOptCtx<'_>, &Opt<'_>, Option<&[u8]>, bool) -> ParseOptResult + 'a,
) -> Opt<'a> {
    let mut opt = Opt::new(Kind::LowlevelCallback(Rc::new(cb)), s, l, h, 0);
    opt.argh = non_empty(a);
    opt
}

/// Handles `-<number>`.
pub fn opt_number_callback<'a>(
    h: &'a (impl Text + ?Sized),
    cb: impl Fn(&Opt<'_>, Option<&[u8]>, bool) -> i32 + 'a,
) -> Opt<'a> {
    Opt::new(Kind::Number(Rc::new(cb)), 0, "", h, PARSE_OPT_NOARG | PARSE_OPT_NONEG)
}

pub fn opt_alias<'a>(s: u8, l: &'a (impl Text + ?Sized), source_long_name: &'a (impl Text + ?Sized)) -> Opt<'a> {
    let mut opt = Opt::new(Kind::Alias(source_long_name.as_ref()), s, l, "", 0);
    opt.help = None;
    opt
}

/// Stores `f`, typically a function pointer, when the subcommand is given.
pub fn opt_subcommand<'a, F: Copy + 'a>(l: &'a (impl Text + ?Sized), v: &'a Cell<Option<F>>, f: F) -> Opt<'a> {
    let kind = Kind::Subcommand { select: Rc::new(move || v.set(Some(f))), addr: addr_of(v) };
    let mut opt = Opt::new(kind, 0, l, "", 0);
    opt.help = None;
    opt
}

/// `OPT_SUBCOMMAND_F()`: a subcommand that is listed with a help text.
pub fn opt_subcommand_f<'a, F: Copy + 'a>(
    l: &'a (impl Text + ?Sized),
    v: &'a Cell<Option<F>>,
    f: F,
    h: &'a (impl Text + ?Sized),
    flags: u32,
) -> Opt<'a> {
    let mut opt = opt_subcommand(l, v, f).flags(flags);
    opt.help = Some(Cow::Borrowed(h.as_ref()));
    opt
}

/// `BUG_ON_OPT_NEG()`.
#[track_caller]
pub fn bug_on_opt_neg(unset: bool) {
    if unset {
        let at = Location::caller();
        bug_fmt(at.file(), at.line(), format_args!("option callback does not expect negation"));
    }
}

/// `BUG_ON_OPT_ARG()`.
#[track_caller]
pub fn bug_on_opt_arg(arg: Option<&[u8]>) {
    if arg.is_some() {
        let at = Location::caller();
        bug_fmt(at.file(), at.line(), format_args!("option callback does not expect an argument"));
    }
}

/// `BUG_ON_OPT_NEG_NOARG()`; evaluates to the argument.
#[track_caller]
pub fn bug_on_opt_neg_noarg(unset: bool, arg: Option<&[u8]>) -> &[u8] {
    bug_on_opt_neg(unset);
    let at = Location::caller();
    arg.unwrap_or_else(|| bug_fmt(at.file(), at.line(), format_args!("option callback expects an argument")))
}

const OPT_LONG: u32 = 0;
const OPT_SHORT: u32 = 1 << 0;
const OPT_UNSET: u32 = 1 << 1;

static DISALLOW_ABBREVIATED_OPTIONS: AtomicBool = AtomicBool::new(false);

#[track_caller]
fn optbug(opt: &Opt<'_>, reason: &str) {
    let at = Location::caller();
    let report = |args: fmt::Arguments<'_>| bug_report_fmt(at.file(), at.line(), args);
    match (opt.long_name, opt.short_name) {
        (Some(l), 0) => report(format_args!("option '{}' {reason}", b(l))),
        (Some(l), s) => report(format_args!("switch '{}' (--{}) {reason}", b(&[s]), b(l))),
        (None, s) => report(format_args!("switch '{}' {reason}", b(&[s]))),
    }
}

fn check_optbug() {
    bug_if_bug(file!(), line!(), format_args!("invalid 'struct option'"));
}

/// `optname()` for the option in messages.
fn optname(opt: &Opt<'_>, flags: u32) -> Vec<u8> {
    if flags & OPT_SHORT != 0 {
        xstrfmt!("switch `{}'", b(&[opt.short_name]))
    } else if flags & OPT_UNSET != 0 {
        xstrfmt!("option `no-{}'", b(opt.long()))
    } else {
        xstrfmt!("option `{}'", b(opt.long()))
    }
}

struct CmdmodeElem<'a> {
    addr: usize,
    watch: Box<dyn CmdmodeWatch + 'a>,
    /// Flags and spelling of the option that last changed the variable.
    opt: Option<(u32, Vec<u8>)>,
}

/// `struct parse_opt_ctx_t`: the state of an incremental parse.
pub struct ParseOptCtx<'a> {
    argv: Vec<Vec<u8>>,
    /// Index in `argv` of C's `ctx->argv[0]`.
    pos: usize,
    total: usize,
    /// Arguments kept so far; its length is C's `cpidx`.
    pub out: Vec<Vec<u8>>,
    /// The rest of the current option word: a stuck argument or more switches.
    pub opt: Option<Vec<u8>>,
    pub prefix: Option<Vec<u8>>,
    flags: u32,
    has_subcommands: bool,
    alias_groups: Vec<[&'a [u8]; 2]>,
    cmdmode_list: Vec<CmdmodeElem<'a>>,
}

impl ParseOptCtx<'_> {
    /// `ctx->argv[0..ctx->argc]`: the current argument and those after it.
    pub fn args(&self) -> &[Vec<u8>] {
        &self.argv[self.pos..]
    }

    pub fn args_mut(&mut self) -> &mut [Vec<u8>] {
        &mut self.argv[self.pos..]
    }

    /// `ctx->argc`.
    pub fn argc(&self) -> usize {
        self.argv.len() - self.pos
    }

    /// All arguments, the index of the current one, and the arguments kept.
    pub(crate) fn parts(&mut self) -> (&mut Vec<Vec<u8>>, usize, &mut Vec<Vec<u8>>) {
        (&mut self.argv, self.pos, &mut self.out)
    }

    /// `ctx->argv += n; ctx->argc -= n`.
    pub fn advance(&mut self, n: usize) {
        self.pos += n;
        assert!(self.pos <= self.argv.len(), "consumed more arguments than there are");
    }

    fn keep_current(&mut self) {
        // One-shot mode leaves argv alone, and the caller ignores `out`.
        if self.flags & PARSE_OPT_ONE_SHOT == 0 {
            let arg = std::mem::take(&mut self.argv[self.pos]);
            self.out.push(arg);
        }
    }

    fn get_arg(&mut self, opt: &Opt<'_>, flags: u32) -> Result<OptString, ParseOptResult> {
        if let Some(arg) = self.opt.take() {
            Ok(Some(arg))
        } else if self.argc() == 1 && opt.has(PARSE_OPT_LASTARG_DEFAULT) {
            Ok(opt.defval.str().map(<[u8]>::to_vec))
        } else if self.argc() > 1 {
            self.pos += 1;
            Ok(Some(self.argv[self.pos].clone()))
        } else {
            error!("{} requires a value", b(&optname(opt, flags)));
            Err(ParseOptResult::Error)
        }
    }
}

fn signed_bounds(bits: u32) -> (i64, i64) {
    let upper = i64::MAX >> (64 - bits);
    (-upper - 1, upper)
}

fn cb_result(ret: i32) -> ParseOptResult {
    if ret != 0 { ParseOptResult::Error } else { ParseOptResult::Done }
}

/// `do_get_value()`; `cmd_arg` receives the argument of a CMDMODE callback.
fn do_get_value(p: &mut ParseOptCtx<'_>, opt: &Opt<'_>, flags: u32, cmd_arg: &mut OptString) -> ParseOptResult {
    use ParseOptResult::{Done, Error};
    let unset = flags & OPT_UNSET != 0;
    let name = || optname(opt, flags);

    if unset && p.opt.is_some() {
        error!("{} takes no value", b(&name()));
        return Error;
    }
    if unset && opt.has(PARSE_OPT_NONEG) {
        error!("{} isn't available", b(&name()));
        return Error;
    }
    if flags & OPT_SHORT == 0 && p.opt.is_some() && opt.has(PARSE_OPT_NOARG) {
        error!("{} takes no value", b(&name()));
        return Error;
    }
    let use_default = opt.has(PARSE_OPT_OPTARG) && p.opt.is_none();

    match &opt.kind {
        Kind::LowlevelCallback(cb) => return cb(p, opt, None, unset),
        Kind::Bit(v) | Kind::Negbit(v) => {
            let set = matches!(opt.kind, Kind::Bit(_)) != unset;
            let mask = opt.defval.int();
            v.save(if set { v.load() | mask } else { v.load() & !mask });
        }
        Kind::Bitop(v, clear) => {
            if unset {
                BUG!("BITOP can't have unset form");
            }
            v.save(v.load() & !clear | opt.defval.int());
        }
        Kind::Countup(v) => {
            let (_, upper_bound) = signed_bounds(v.bits());
            let value = v.load().max(0);
            if unset {
                v.save(0);
            } else if value < upper_bound {
                v.save(value + 1);
            } else {
                error!("value for {} exceeds {}", b(&name()), upper_bound);
                return Error;
            }
        }
        Kind::SetInt(v) => v.save(if unset { 0 } else { opt.defval.int() }),
        Kind::SetValue(set) => set(),
        Kind::String(v) => {
            if unset {
                v.store(None);
            } else if use_default {
                v.store(opt.defval.str().map(<[u8]>::to_vec));
            } else {
                match p.get_arg(opt, flags) {
                    Ok(arg) => v.store(arg),
                    Err(e) => return e,
                }
            }
        }
        Kind::Filename(v) => {
            let value = if unset {
                None
            } else if use_default {
                opt.defval.str().map(<[u8]>::to_vec)
            } else {
                match p.get_arg(opt, flags) {
                    Ok(arg) => arg,
                    Err(e) => return e,
                }
            };
            let Some(value) = value else {
                return Done;
            };
            let (is_optional, value) = match value.strip_prefix(b":(optional)") {
                Some(rest) => (true, rest),
                None => (false, &value[..]),
            };
            let value = (!value.is_empty()).then(|| prefix_filename_except_for_dash(p.prefix.as_deref(), value));
            if is_optional && value.is_none() {
                // Upstream passes NULL to stat(), which fails with EFAULT.
                set_errno(libc::EFAULT);
                die_errno!("could not stat {}", "(null)");
            }
            if !(is_optional && value.as_deref().is_some_and(is_missing_file)) {
                v.store(value);
            }
        }
        Kind::Callback(_) | Kind::CallbackLl(_) => {
            let arg = if unset || opt.has(PARSE_OPT_NOARG) || use_default {
                None
            } else {
                match p.get_arg(opt, flags) {
                    Ok(arg) => arg,
                    Err(_) => return Error,
                }
            };
            if opt.has(PARSE_OPT_CMDMODE) {
                cmd_arg.clone_from(&arg);
            }
            return match &opt.kind {
                Kind::Callback(cb) => cb_result(cb(opt, arg.as_deref(), unset)),
                Kind::CallbackLl(cb) => cb(p, opt, arg.as_deref(), unset),
                _ => unreachable!("only callbacks reach this arm"),
            };
        }
        Kind::Integer(v) | Kind::Unsigned(v) => {
            if unset {
                v.save(0);
                return Done;
            }
            if use_default {
                v.save(opt.defval.int());
                return Done;
            }
            let arg = match p.get_arg(opt, flags) {
                Ok(Some(arg)) => arg,
                Ok(None) => BUG!("{} needs a string default", b(&name())),
                Err(_) => return Error,
            };
            if arg.is_empty() {
                error!("{} expects a numerical value", b(&name()));
                return Error;
            }
            let range = |lower: &dyn fmt::Display, upper: &dyn fmt::Display| {
                error!("value {} for {} not in range [{lower},{upper}]", b(&arg), b(&name()));
                Error
            };
            if matches!(opt.kind, Kind::Integer(_)) {
                let (lower, upper) = signed_bounds(v.bits());
                match git_parse_signed(&arg, upper) {
                    Some(value) if value >= lower => v.save(value),
                    Some(_) => return range(&lower, &upper),
                    None if errno() == libc::ERANGE => return range(&lower, &upper),
                    None => {
                        error!("{} expects an integer value with an optional k/m/g suffix", b(&name()));
                        return Error;
                    }
                }
            } else {
                let upper = u64::MAX >> (64 - v.bits());
                match git_parse_unsigned(&arg, upper) {
                    Some(value) => v.save(value as i64),
                    // Upstream prints the limit with PRIdMAX.
                    None if errno() == libc::ERANGE => return range(&0, &(upper as i64)),
                    None => {
                        error!("{} expects a non-negative integer value with an optional k/m/g suffix", b(&name()));
                        return Error;
                    }
                }
            }
        }
        Kind::Group | Kind::Number(_) | Kind::Alias(_) | Kind::Subcommand { .. } => {
            BUG!("option type of {} should not happen", b(&name()))
        }
    }
    Done
}

fn build_cmdmode_list<'a>(opts: &[Opt<'a>]) -> Vec<CmdmodeElem<'a>> {
    let mut list: Vec<CmdmodeElem<'a>> = Vec::new();
    for var in opts.iter().filter_map(|o| o.cmdmode) {
        let addr = var.addr();
        if !list.iter().any(|e| e.addr == addr) {
            // Newest first, which decides the conflict reported first.
            list.insert(0, CmdmodeElem { addr, watch: var.watch(), opt: None });
        }
    }
    list
}

fn optnamearg(opt: &Opt<'_>, arg: Option<&[u8]>, flags: u32) -> Vec<u8> {
    let value = b(arg.unwrap_or(b""));
    if flags & OPT_SHORT != 0 {
        return xstrfmt!("-{}{}", b(&[opt.short_name]), value);
    }
    let no = if flags & OPT_UNSET != 0 { "no-" } else { "" };
    xstrfmt!("--{}{}{}{}", no, b(opt.long()), if arg.is_some() { "=" } else { "" }, value)
}

fn get_value(p: &mut ParseOptCtx<'_>, opt: &Opt<'_>, flags: u32) -> ParseOptResult {
    let mut arg = None;
    let result = do_get_value(p, opt, flags, &mut arg);
    for elem in &mut p.cmdmode_list {
        if !elem.watch.changed() {
            continue;
        }
        if let Some((other_flags, other)) = &elem.opt
            && (other_flags | opt.flags) & PARSE_OPT_CMDMODE != 0
        {
            if result != ParseOptResult::Done {
                return result;
            }
            error!(
                "options '{}' and '{}' cannot be used together",
                b(&optnamearg(opt, arg.as_deref(), flags)),
                b(other)
            );
            return ParseOptResult::Error;
        }
        elem.opt = Some((opt.flags, optnamearg(opt, arg.as_deref(), flags)));
        elem.watch.update();
    }
    result
}

/// Consumes `len` bytes of the current switch cluster.
fn eat_switches(p: &mut ParseOptCtx<'_>, len: usize) {
    if let Some(opt) = &mut p.opt {
        opt.drain(..len);
    }
    p.opt.take_if(|opt| opt.is_empty());
}

fn parse_short_opt(p: &mut ParseOptCtx<'_>, options: &[Opt<'_>]) -> ParseOptResult {
    let switches = p.opt.as_deref().unwrap_or(b"");
    if let Some(opt) = options.iter().find(|o| o.short_name != 0 && switches.first() == Some(&o.short_name)) {
        eat_switches(p, 1);
        return get_value(p, opt, OPT_SHORT);
    }
    // Explicit one-digit options took precedence above.
    let len = switches.iter().take_while(|c| c.is_ascii_digit()).count();
    if len > 0 {
        for opt in options.iter().rev() {
            if let Kind::Number(cb) = &opt.kind {
                let arg = switches[..len].to_vec();
                eat_switches(p, len);
                return cb_result(cb(opt, Some(&arg), false));
            }
        }
    }
    ParseOptResult::Unknown
}

#[derive(Clone, Copy)]
struct ParsedOption<'o, 'a> {
    option: &'o Opt<'a>,
    flags: u32,
}

impl ParsedOption<'_, '_> {
    fn no(&self) -> &'static str {
        if self.flags & OPT_UNSET != 0 { "no-" } else { "" }
    }
}

impl fmt::Display for ParsedOption<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "--{}{}", self.no(), b(self.option.long()))
    }
}

enum LongOptLookup<'o, 'a, 's> {
    /// An exact match and the value after `=`, if any.
    Exact(ParsedOption<'o, 'a>, Option<&'s [u8]>),
    /// An unambiguous abbreviation, likewise.
    Abbrev(ParsedOption<'o, 'a>, Option<&'s [u8]>),
    /// Two candidates: the last one, and one that it conflicts with.
    Ambiguous(ParsedOption<'o, 'a>, ParsedOption<'o, 'a>),
    Unknown,
}

/// `lookup_long_opt()`: finds the option named by `arg`, which has no leading
/// `--`, without acting on it.
fn lookup_long_opt<'o, 'a, 's>(
    alias_groups: &[[&[u8]; 2]],
    keep_unknown: bool,
    arg: &'s [u8],
    options: &'o [Opt<'a>],
) -> LongOptLookup<'o, 'a, 's> {
    let arg_end = arg.iter().position(|&c| c == b'=').unwrap_or(arg.len());
    let mut flags = OPT_LONG;
    let mut arg_start = 0;
    let mut starts_with_no_no = false;
    if arg.starts_with(b"no-") {
        if arg[3..].starts_with(b"no-") {
            arg_start = 6;
            starts_with_no_no = true;
        } else {
            arg_start = 3;
            flags |= OPT_UNSET;
        }
    }

    let is_alias = |one: &Opt<'_>, another: &Opt<'_>| {
        // Are both from the same family?
        let member = |g: &[&[u8]; 2], o: &Opt<'_>| o.long_name.is_some_and(|l| g.contains(&l));
        alias_groups.iter().any(|g| member(g, one) && member(g, another))
    };
    let mut abbrev: Option<ParsedOption<'o, 'a>> = None;
    let mut ambiguous: Option<ParsedOption<'o, 'a>> = None;
    let mut register_abbrev = |option: &'o Opt<'a>, flags: u32| {
        if keep_unknown {
            return;
        }
        // Without an exact match later, a second candidate is an error.
        if let Some(prev) = abbrev
            && !(prev.flags == flags && is_alias(prev.option, option))
        {
            ambiguous = Some(prev);
        }
        abbrev = Some(ParsedOption { option, flags });
    };

    for option in options {
        if matches!(option.kind, Kind::Subcommand { .. }) {
            continue;
        }
        let Some(mut long_name) = option.long_name else {
            continue;
        };
        let mut opt_flags = OPT_LONG;
        let allow_unset = !option.has(PARSE_OPT_NONEG);
        if let Some(rest) = long_name.strip_prefix(b"no-") {
            long_name = rest;
            opt_flags |= OPT_UNSET;
        } else if starts_with_no_no {
            continue;
        }
        if (flags ^ opt_flags) & OPT_UNSET != 0 && !allow_unset {
            continue;
        }
        if let Some(rest) = arg[arg_start..].strip_prefix(long_name) {
            let stuck = match rest {
                [] => None,
                [b'=', value @ ..] => Some(value),
                _ => continue,
            };
            return LongOptLookup::Exact(ParsedOption { option, flags: flags ^ opt_flags }, stuck);
        }
        // Abbreviated?
        if long_name.starts_with(&arg[arg_start..arg_end]) {
            register_abbrev(option, flags ^ opt_flags);
        }
        // Negated and abbreviated very much?
        if allow_unset && b"no-".starts_with(arg) {
            register_abbrev(option, OPT_UNSET ^ opt_flags);
        }
    }

    match (abbrev, ambiguous) {
        (Some(found), Some(other)) => LongOptLookup::Ambiguous(found, other),
        (Some(found), None) => LongOptLookup::Abbrev(found, arg.get(arg_end + 1..)),
        _ => LongOptLookup::Unknown,
    }
}

fn parse_long_opt(p: &mut ParseOptCtx<'_>, arg: &[u8], options: &[Opt<'_>]) -> ParseOptResult {
    let keep_unknown = p.flags & PARSE_OPT_KEEP_UNKNOWN_OPT != 0;
    let result = lookup_long_opt(&p.alias_groups, keep_unknown, arg, options);
    if matches!(result, LongOptLookup::Abbrev(..) | LongOptLookup::Ambiguous(..))
        && DISALLOW_ABBREVIATED_OPTIONS.load(Ordering::Relaxed)
    {
        let end = arg.iter().position(|&c| c == b'=').unwrap_or(arg.len());
        die!("disallowed abbreviated or ambiguous option '{}'", b(&arg[..end]));
    }
    match result {
        LongOptLookup::Unknown => ParseOptResult::Unknown,
        LongOptLookup::Ambiguous(found, other) => {
            error!(
                "ambiguous option: {} (could be --{}{} or --{}{})",
                b(arg),
                other.no(),
                b(other.option.long()),
                found.no(),
                b(found.option.long())
            );
            ParseOptResult::HelpError
        }
        LongOptLookup::Abbrev(found, stuck) | LongOptLookup::Exact(found, stuck) => {
            p.opt = stuck.map(<[u8]>::to_vec);
            get_value(p, found.option, found.flags)
        }
    }
}

fn parse_nodash_opt(p: &mut ParseOptCtx<'_>, arg: &[u8], options: &[Opt<'_>]) -> ParseOptResult {
    match options.iter().find(|o| o.has(PARSE_OPT_NODASH) && arg == [o.short_name]) {
        Some(opt) => get_value(p, opt, OPT_SHORT),
        None => ParseOptResult::Error,
    }
}

fn parse_subcommand(arg: &[u8], options: &[Opt<'_>]) -> bool {
    for opt in options {
        if let Kind::Subcommand { select, .. } = &opt.kind
            && opt.long_name == Some(arg)
        {
            select();
            return true;
        }
    }
    false
}

fn check_typos(arg: &[u8], options: &[Opt<'_>]) {
    if arg.len() < 3 {
        return;
    }
    if arg.starts_with(b"no-") || options.iter().any(|o| o.long_name.is_some_and(|l| l.starts_with(arg))) {
        error!("did you mean `--{}` (with two dashes)?", b(arg));
        stdio::exit(129);
    }
}

/// `parse_options_check()`. Checks for missing or duplicate callbacks and for
/// invalid precisions are not needed, since such options cannot be built.
fn parse_options_check(opts: &[Opt<'_>]) {
    let mut short_opts = [false; 128];
    let mut saw_number_option = false;
    let mut subcommand_value = None;

    for opt in opts {
        if opt.has(PARSE_OPT_LASTARG_DEFAULT) && opt.has(PARSE_OPT_OPTARG) {
            optbug(opt, "uses incompatible flags LASTARG_DEFAULT and OPTARG");
        }
        if opt.short_name >= 0x7f {
            optbug(opt, "invalid short name");
        } else if opt.short_name != 0 && std::mem::replace(&mut short_opts[usize::from(opt.short_name)], true) {
            optbug(opt, "short name already used");
        }
        if matches!(opt.kind, Kind::Number(_)) && std::mem::replace(&mut saw_number_option, true) {
            optbug(opt, "duplicate numerical option");
        }
        if opt.has(PARSE_OPT_NODASH)
            && (opt.has(PARSE_OPT_OPTARG)
                || !opt.has(PARSE_OPT_NOARG)
                || !opt.has(PARSE_OPT_NONEG)
                || opt.long_name.is_some())
        {
            optbug(opt, "uses feature not supported for dashless options");
        }
        if opt.has(PARSE_OPT_EARLY) && opt.long_name.is_none() {
            optbug(opt, "uses PARSE_OPT_EARLY, which needs a long name");
        }
        if opt.has(PARSE_OPT_CMDMODE) && opt.cmdmode.is_none() {
            optbug(opt, "uses PARSE_OPT_CMDMODE without Opt::cmdmode()");
        }
        if matches!(opt.kind, Kind::SetInt(_))
            && opt.defval.int() == 0
            && opt.long_name.is_some()
            && !opt.has(PARSE_OPT_NONEG)
        {
            optbug(opt, "OPTION_SET_INT 0 should not be negatable");
        }
        let int_slot = match &opt.kind {
            Kind::SetInt(v) | Kind::Bit(v) | Kind::Negbit(v) | Kind::Bitop(v, _) | Kind::Countup(v) => Some(v),
            _ => None,
        };
        if let Some(v) = int_slot {
            let (lower, upper) = signed_bounds(v.bits());
            if !(lower..=upper).contains(&opt.defval.int()) {
                optbug(opt, "has invalid defval");
            }
        }
        match &opt.kind {
            Kind::SetValue(_) | Kind::Number(_) if opt.has(PARSE_OPT_OPTARG) || !opt.has(PARSE_OPT_NOARG) => {
                optbug(opt, "should not accept an argument");
            }
            _ if int_slot.is_some() && (opt.has(PARSE_OPT_OPTARG) || !opt.has(PARSE_OPT_NOARG)) => {
                optbug(opt, "should not accept an argument");
            }
            Kind::SetValue(_) if !opt.has(PARSE_OPT_NONEG) => optbug(opt, "has no value for the negated form"),
            Kind::Alias(_) => optbug(
                opt,
                "OPT_ALIAS() should not remain at this point. Are you using parse_options_step() directly?\n\
                 That case is not supported yet.",
            ),
            Kind::Subcommand { addr, .. } => {
                if opt.has(PARSE_OPT_EARLY) {
                    optbug(opt, "OPTION_SUBCOMMAND does not support PARSE_OPT_EARLY");
                }
                if subcommand_value.get_or_insert(*addr) != addr {
                    optbug(opt, "all OPTION_SUBCOMMANDs need the same value");
                }
            }
            _ => {}
        }
        if opt.argh.is_some_and(|a| a.contains(&b' ') || a.contains(&b'_')) {
            optbug(opt, "multi-word argh should use dash to separate words");
        }
    }
    check_optbug();
}

fn parse_options_check_harder(opts: &[Opt<'_>]) {
    let mut long_names = HashSet::new();
    for opt in opts {
        if opt.long_name.is_some_and(|l| !long_names.insert(l)) {
            optbug(opt, "long name already used");
        }
    }
    check_optbug();
}

fn start_at<'a>(
    argv: Vec<Vec<u8>>,
    at: usize,
    prefix: Option<&[u8]>,
    options: &[Opt<'a>],
    flags: u32,
    alias_groups: Vec<[&'a [u8]; 2]>,
) -> ParseOptCtx<'a> {
    let has = |f: u32| flags & f != 0;
    let pos = (at + usize::from(!has(PARSE_OPT_ONE_SHOT))).min(argv.len());
    let has_subcommands = options.iter().any(|o| matches!(o.kind, Kind::Subcommand { .. }));
    if !has_subcommands && has(PARSE_OPT_SUBCOMMAND_OPTIONAL) {
        BUG!("Using PARSE_OPT_SUBCOMMAND_OPTIONAL without subcommands");
    }
    if has_subcommands {
        if has(PARSE_OPT_STOP_AT_NON_OPTION) {
            BUG!("subcommands are incompatible with PARSE_OPT_STOP_AT_NON_OPTION");
        }
        if !has(PARSE_OPT_SUBCOMMAND_OPTIONAL) {
            if has(PARSE_OPT_KEEP_UNKNOWN_OPT) {
                BUG!(
                    "subcommands are incompatible with PARSE_OPT_KEEP_UNKNOWN_OPT unless in combination with PARSE_OPT_SUBCOMMAND_OPTIONAL"
                );
            }
            if has(PARSE_OPT_KEEP_DASHDASH) {
                BUG!(
                    "subcommands are incompatible with PARSE_OPT_KEEP_DASHDASH unless in combination with PARSE_OPT_SUBCOMMAND_OPTIONAL"
                );
            }
        }
    }
    if has(PARSE_OPT_KEEP_UNKNOWN_OPT) && has(PARSE_OPT_STOP_AT_NON_OPTION) && !has(PARSE_OPT_ONE_SHOT) {
        BUG!("STOP_AT_NON_OPTION and KEEP_UNKNOWN don't go together");
    }
    if has(PARSE_OPT_ONE_SHOT) && has(PARSE_OPT_KEEP_ARGV0) {
        BUG!("Can't keep argv0 if you don't have it");
    }
    parse_options_check(options);
    ParseOptCtx {
        total: argv.len() - pos,
        out: if has(PARSE_OPT_KEEP_ARGV0) { argv[..pos].to_vec() } else { Vec::new() },
        argv,
        pos,
        opt: None,
        prefix: prefix.map(<[u8]>::to_vec),
        flags,
        has_subcommands,
        alias_groups,
        cmdmode_list: build_cmdmode_list(options),
    }
}

/// Starts an incremental parse; continue with [`parse_options_step`].
pub fn parse_options_start<'a>(
    argv: Vec<Vec<u8>>,
    prefix: Option<&[u8]>,
    options: &[Opt<'a>],
    flags: u32,
) -> ParseOptCtx<'a> {
    start_at(argv, 0, prefix, options, flags, Vec::new())
}

fn show_negated_gitcomp(out: &mut Vec<u8>, opts: &[Opt<'_>], show_all: bool, mut nr_noopts: i32) {
    let mut printed_dashdash = false;
    for opt in opts {
        let Some(long_name) = opt.long_name else {
            continue;
        };
        if !show_all && opt.has(PARSE_OPT_HIDDEN | PARSE_OPT_NOCOMPLETE) || opt.has(PARSE_OPT_NONEG) {
            continue;
        }
        let has_unset_form = match opt.kind {
            Kind::String(_)
            | Kind::Filename(_)
            | Kind::Integer(_)
            | Kind::Unsigned(_)
            | Kind::Callback(_)
            | Kind::CallbackLl(_)
            | Kind::Bit(_)
            | Kind::Negbit(_)
            | Kind::Countup(_)
            | Kind::SetInt(_)
            | Kind::SetValue(_) => true,
            Kind::Group
            | Kind::Number(_)
            | Kind::Alias(_)
            | Kind::Subcommand { .. }
            | Kind::Bitop(..)
            | Kind::LowlevelCallback(_) => false,
        };
        if !has_unset_form {
            continue;
        }
        if let Some(name) = long_name.strip_prefix(b"no-") {
            if nr_noopts < 0 {
                out.extend_from_slice(b" --");
                out.extend_from_slice(name);
            }
        } else if nr_noopts >= 0 {
            if nr_noopts != 0 && !printed_dashdash {
                out.extend_from_slice(b" --");
                printed_dashdash = true;
            }
            out.extend_from_slice(b" --no-");
            out.extend_from_slice(long_name);
            nr_noopts += 1;
        }
    }
}

/// Whether the option consumes the next argument when no value is stuck to
/// it. PARSE_OPT_LASTARG_DEFAULT options count, although the last one does not.
pub fn parse_options_takes_argument(opt: &Opt<'_>) -> bool {
    matches!(
        opt.kind,
        Kind::String(_)
            | Kind::Filename(_)
            | Kind::Integer(_)
            | Kind::Unsigned(_)
            | Kind::Callback(_)
            | Kind::CallbackLl(_)
    ) && !opt.has(PARSE_OPT_NOARG | PARSE_OPT_OPTARG)
}

fn show_gitcomp(opts: &[Opt<'_>], show_all: bool) -> ParseOptResult {
    let mut out = Vec::new();
    let mut nr_noopts = 0;
    for opt in opts {
        let Some(long_name) = opt.long_name else {
            continue;
        };
        if !show_all && opt.has(PARSE_OPT_HIDDEN | PARSE_OPT_NOCOMPLETE | PARSE_OPT_FROM_ALIAS) {
            continue;
        }
        let (mut prefix, mut suffix) = ("--", "");
        match opt.kind {
            Kind::Subcommand { .. } => prefix = "",
            Kind::Group => continue,
            _ if parse_options_takes_argument(opt) && !opt.has(PARSE_OPT_LASTARG_DEFAULT) => suffix = "=",
            _ => {}
        }
        if opt.has(PARSE_OPT_COMP_ARG) {
            suffix = "=";
        }
        if long_name.starts_with(b"no-") {
            nr_noopts += 1;
        }
        let space = if out.is_empty() { "" } else { " " };
        addf!(out, "{space}{prefix}{}{suffix}", b(long_name));
    }
    show_negated_gitcomp(&mut out, opts, show_all, -1);
    show_negated_gitcomp(&mut out, opts, show_all, nr_noopts);
    stdio::puts(&out);
    ParseOptResult::Complete
}

/// `preprocess_options()`: replaces `OPT_ALIAS()` entries by copies of their
/// source, and returns the pairs of related names.
fn preprocess_options<'a>(options: &[Opt<'a>]) -> Option<(Vec<Opt<'a>>, Vec<[&'a [u8]; 2]>)> {
    if !options.iter().any(|o| matches!(o.kind, Kind::Alias(_))) {
        return None;
    }
    let mut groups = Vec::new();
    let newopt = options
        .iter()
        .map(|opt| {
            let Kind::Alias(source) = opt.kind else {
                return opt.clone();
            };
            let Some(long_name) = opt.long_name else {
                BUG!("An alias must have long option name");
            };
            let Some(orig) = options.iter().find(|o| o.long_name == Some(source)) else {
                BUG!("could not find source option '{}' of alias '{}'", b(source), b(long_name));
            };
            if matches!(orig.kind, Kind::Alias(_)) {
                BUG!("No please. Nested aliases are not supported.");
            }
            groups.push([long_name, source]);
            Opt {
                short_name: opt.short_name,
                long_name: Some(long_name),
                help: Some(Cow::Owned(xstrfmt!(_("alias of --{}"), b(source)))),
                flags: orig.flags | opt.flags | PARSE_OPT_FROM_ALIAS,
                ..orig.clone()
            }
        })
        .collect();
    Some((newopt, groups))
}

enum Step {
    /// The argument was handled; go on with the next one.
    Next,
    Break,
    Unknown,
    Return(ParseOptResult),
}

fn step_one(ctx: &mut ParseOptCtx<'_>, options: &[Opt<'_>], usage: &[&[u8]]) -> Step {
    use ParseOptResult as R;
    let flags = ctx.flags;
    let internal_help = flags & PARSE_OPT_NO_INTERNAL_HELP == 0;
    let arg = ctx.args()[0].clone();
    let help = |full, err| Step::Return(usage_with_options_internal(Some(flags), usage, options, full, err));

    if arg.first() != Some(&b'-') || arg.len() == 1 {
        if parse_nodash_opt(ctx, &arg, options) == R::Done {
            return Step::Next;
        }
        if !ctx.has_subcommands {
            if flags & PARSE_OPT_STOP_AT_NON_OPTION != 0 {
                return Step::Return(R::NonOption);
            }
            ctx.keep_current();
            return Step::Next;
        }
        if parse_subcommand(&arg, options) {
            return Step::Return(R::Subcommand);
        }
        if flags & PARSE_OPT_SUBCOMMAND_OPTIONAL != 0 {
            // The command has a default operation mode, which this argument
            // and all remaining ones are meant for.
            return Step::Return(R::Done);
        }
        error!("unknown subcommand: `{}'", b(&arg));
        usage_with_options(usage, options);
    }

    // A lone -h asks for help.
    if internal_help && ctx.total == 1 && arg == b"-h" {
        return help(false, false);
    }
    // git-completion.bash asks with a lone option.
    if ctx.total == 1 && arg == b"--git-completion-helper" {
        return Step::Return(show_gitcomp(options, false));
    }
    if ctx.total == 1 && arg == b"--git-completion-helper-all" {
        return Step::Return(show_gitcomp(options, true));
    }

    if arg[1] != b'-' {
        ctx.opt = Some(arg[1..].to_vec());
        let mut first = true;
        while ctx.opt.is_some() {
            match parse_short_opt(ctx, options) {
                R::Error => return Step::Return(R::Error),
                R::Unknown => {
                    let Some(rest) = ctx.opt.clone() else {
                        BUG!("an unknown switch must leave its name");
                    };
                    if first {
                        check_typos(&arg[1..], options);
                    }
                    if internal_help && rest[0] == b'h' {
                        return help(false, false);
                    }
                    if !first {
                        // Hide that aggregated switches were being parsed.
                        ctx.args_mut()[0] = [b"-", &rest[..]].concat();
                    }
                    return Step::Unknown;
                }
                R::Done => {}
                _ => BUG!("parse_short_opt() cannot return these"),
            }
            if first && ctx.opt.is_some() {
                check_typos(&arg[1..], options);
            }
            first = false;
        }
        return Step::Next;
    }

    if arg == b"--" {
        if flags & PARSE_OPT_KEEP_DASHDASH == 0 {
            ctx.advance(1);
        }
        return Step::Break;
    }
    if arg == b"--end-of-options" {
        if flags & PARSE_OPT_KEEP_UNKNOWN_OPT == 0 {
            ctx.advance(1);
        }
        return Step::Break;
    }

    if internal_help && arg == b"--help-all" {
        return help(true, false);
    }
    if internal_help && arg == b"--help" {
        return help(false, false);
    }
    match parse_long_opt(ctx, &arg[2..], options) {
        R::Error => Step::Return(R::Error),
        R::Unknown => Step::Unknown,
        R::Help => help(false, false),
        R::HelpError => help(false, true),
        R::Done => Step::Next,
        _ => BUG!("parse_long_opt() cannot return these"),
    }
}

/// Parses until something needs the caller's attention.
pub fn parse_options_step(
    ctx: &mut ParseOptCtx<'_>,
    options: &[Opt<'_>],
    usage: &[impl AsRef<[u8]>],
) -> ParseOptResult {
    let usage: Vec<&[u8]> = usage.iter().map(AsRef::as_ref).collect();
    let has = |f: u32, flags: u32| flags & f != 0;
    // An unknown short option leaves this set.
    ctx.opt = None;

    while ctx.argc() > 0 {
        if has(PARSE_OPT_ONE_SHOT, ctx.flags) && ctx.argc() != ctx.total {
            break;
        }
        match step_one(ctx, options, &usage) {
            Step::Next => {}
            Step::Break => break,
            Step::Return(r) => return r,
            Step::Unknown => {
                if has(PARSE_OPT_ONE_SHOT, ctx.flags) {
                    break;
                }
                let keep_unknown = has(PARSE_OPT_KEEP_UNKNOWN_OPT, ctx.flags);
                if ctx.has_subcommands && has(PARSE_OPT_SUBCOMMAND_OPTIONAL, ctx.flags) && keep_unknown {
                    // This option and all remaining arguments are meant for
                    // the default operation mode.
                    return ParseOptResult::Done;
                }
                if !keep_unknown {
                    return ParseOptResult::Unknown;
                }
                ctx.keep_current();
                ctx.opt = None;
            }
        }
        ctx.advance(1);
    }
    ParseOptResult::Done
}

/// Finishes an incremental parse and returns the arguments that are left.
pub fn parse_options_end(mut ctx: ParseOptCtx<'_>) -> Vec<Vec<u8>> {
    ctx.out.extend(ctx.argv.drain(ctx.pos..));
    ctx.out
}

/// Parses `args` and leaves the arguments that are not options in it.
///
/// `args[0]` is the program name and dropped unless PARSE_OPT_KEEP_ARGV0 is
/// given. Exits on errors and after showing help. An empty `usage` stands for
/// C's NULL: nothing is printed. Returns `args.len()`.
///
/// With PARSE_OPT_ONE_SHOT, `args` has no program name and is left alone, and
/// the result is the number of arguments consumed; see also
/// [`parse_options_one_shot`].
pub fn parse_options(
    args: &mut Vec<Vec<u8>>,
    prefix: Option<&[u8]>,
    options: &[Opt<'_>],
    usage: &[impl AsRef<[u8]>],
    flags: u32,
) -> usize {
    parse_options_at(args, 0, prefix, options, usage, flags)
}

/// `parse_options(argc - at, argv + at, ..., flags | PARSE_OPT_ONE_SHOT)`.
pub fn parse_options_one_shot(
    args: &mut Vec<Vec<u8>>,
    at: usize,
    prefix: Option<&[u8]>,
    options: &[Opt<'_>],
    usage: &[impl AsRef<[u8]>],
    flags: u32,
) -> usize {
    parse_options_at(args, at, prefix, options, usage, flags | PARSE_OPT_ONE_SHOT)
}

fn disallow_abbreviated_options() -> bool {
    git_env_bool("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS", false)
}

fn parse_options_at(
    args: &mut Vec<Vec<u8>>,
    at: usize,
    prefix: Option<&[u8]>,
    options: &[Opt<'_>],
    usage: &[impl AsRef<[u8]>],
    flags: u32,
) -> usize {
    DISALLOW_ABBREVIATED_OPTIONS.store(disallow_abbreviated_options(), Ordering::Relaxed);

    let preprocessed = preprocess_options(options);
    let (options, alias_groups) = match &preprocessed {
        Some((options, groups)) => (&options[..], groups.clone()),
        None => (options, Vec::new()),
    };
    let mut ctx = start_at(std::mem::take(args), at, prefix, options, flags, alias_groups);
    match parse_options_step(&mut ctx, options, usage) {
        ParseOptResult::Help | ParseOptResult::Complete => stdio::exit(0),
        ParseOptResult::HelpError | ParseOptResult::Error => stdio::exit(129),
        ParseOptResult::NonOption | ParseOptResult::Subcommand => {}
        ParseOptResult::Done => {
            if ctx.has_subcommands && flags & PARSE_OPT_SUBCOMMAND_OPTIONAL == 0 {
                error!("need a subcommand");
                usage_with_options(usage, options);
            }
        }
        ParseOptResult::Unknown => {
            let arg = &ctx.args()[0];
            if arg.get(1) == Some(&b'-') {
                error!("unknown option `{}'", b(&arg[2..]));
            } else {
                match ctx.opt.as_deref() {
                    Some([c, ..]) if c.is_ascii() => error!("unknown switch `{}'", b(&[*c])),
                    _ => error!("unknown non-ascii option in string: `{}'", b(arg)),
                };
            }
            usage_with_options(usage, options);
        }
    }

    if flags & PARSE_OPT_ONE_SHOT != 0 {
        precompose_argv_prefix(&mut ctx.argv[at..], None);
        let consumed = ctx.total - ctx.argc();
        *args = ctx.argv;
        return consumed;
    }
    *args = parse_options_end(ctx);
    precompose_argv_prefix(args, None);
    args.len()
}

/// Stop at any argument that is not an option.
pub const EARLY_SCAN_STOP_AT_NON_OPTION: u32 = 1 << 0;

/// Looks for PARSE_OPT_EARLY options before the real parse, without being
/// fooled by option values. `args` has no program name.
///
/// `f` receives the option, its value, whether it was negated, and its index;
/// it stops the scan by returning true. The scan also stops at anything it
/// cannot skip reliably: `--`, `--end-of-options`, short options, unknown or
/// ambiguous ones, low-level callbacks, and options that `parse_options()`
/// would reject. Returns the index of the first argument not consumed. See
/// parse-options.h for how callers must match the later `parse_options()`.
pub fn early_scan_options(
    args: &[Vec<u8>],
    options: &[Opt<'_>],
    flags: u32,
    mut f: impl FnMut(&Opt<'_>, Option<&[u8]>, bool, usize) -> bool,
) -> usize {
    let disallow_abbrev = disallow_abbreviated_options();
    let preprocessed = preprocess_options(options);
    let (options, alias_groups) = match &preprocessed {
        Some((options, groups)) => (&options[..], &groups[..]),
        None => (options, &[][..]),
    };
    parse_options_check(options);

    let mut i = 0;
    while let Some(arg) = args.get(i) {
        let pos = i;
        if arg == b"--" || arg == b"--end-of-options" {
            return pos;
        }
        if arg.first() != Some(&b'-') || arg.len() == 1 {
            if flags & EARLY_SCAN_STOP_AT_NON_OPTION != 0 {
                return pos;
            }
            i += 1;
            continue;
        }
        let Some(name) = arg.strip_prefix(b"--") else {
            return pos;
        };
        let (found, mut value) = match lookup_long_opt(alias_groups, false, name, options) {
            LongOptLookup::Exact(found, stuck) => (found, stuck),
            LongOptLookup::Abbrev(found, stuck) if !disallow_abbrev => (found, stuck),
            _ => return pos,
        };
        let opt = found.option;
        // A low-level callback may consume any number of arguments.
        if matches!(opt.kind, Kind::CallbackLl(_) | Kind::LowlevelCallback(_)) {
            return pos;
        }
        let unset = found.flags & OPT_UNSET != 0;
        if value.is_some() && (unset || opt.has(PARSE_OPT_NOARG)) {
            return pos;
        }
        if value.is_none() && !unset && parse_options_takes_argument(opt) {
            if let Some(next) = args.get(pos + 1) {
                value = Some(next);
                i += 1;
            } else if !opt.has(PARSE_OPT_LASTARG_DEFAULT) {
                return pos;
            }
        }
        i += 1;
        if opt.has(PARSE_OPT_EARLY) && f(opt, value, unset, pos) {
            return i;
        }
    }
    i
}

/// The text of a message, and where each call of stdio in C ends: on standard error, which has no
/// buffer, each of them is a write of its own.
#[derive(Default)]
struct Writes {
    text: Vec<u8>,
    ends: Vec<usize>,
}

impl Writes {
    fn add(&mut self, piece: impl AsRef<[u8]>) {
        self.text.extend_from_slice(piece.as_ref());
        self.ends.push(self.text.len());
    }

    fn to_stderr(&self) {
        let mut start = 0;
        for &end in &self.ends {
            if start < end {
                eprintf!("{}", b(&self.text[start..end]));
            }
            start = end;
        }
    }
}

fn usage_argh(opt: &Opt<'_>, out: &mut Writes) -> usize {
    let literal =
        opt.has(PARSE_OPT_LITERAL_ARGHELP) || opt.argh.is_none_or(|a| a.iter().any(|c| b"()<>[]|".contains(c)));
    let argh = gettext(opt.argh.unwrap_or(b"..."));
    let argh = b(&argh);
    let text = match (opt.has(PARSE_OPT_OPTARG), opt.long_name.is_some(), literal) {
        (true, true, true) => xstrfmt!("[={argh}]"),
        (true, true, false) => tr!("[=<{argh}>]").0,
        (true, false, true) => xstrfmt!("[{argh}]"),
        (true, false, false) => tr!("[<{argh}>]").0,
        (false, _, true) => xstrfmt!(" {argh}"),
        (false, _, false) => tr!(" <{argh}>").0,
    };
    out.add(&text);
    utf8_strwidth(&text) as usize
}

const USAGE_INDENT: &[u8] = b"    ";
const USAGE_OPTS_WIDTH: usize = 26;

fn usage_padding(out: &mut Writes, pos: usize) {
    if pos < USAGE_OPTS_WIDTH {
        out.add(xstrfmt!("{:1$}", "", USAGE_OPTS_WIDTH - pos));
    } else {
        out.add(xstrfmt!("\n{:1$}", "", USAGE_OPTS_WIDTH));
    }
}

/// Returns the width printed and the positive form of a `no-` option.
fn usage_print_flag<'a>(opt: &Opt<'a>, out: &mut Writes) -> (usize, Option<&'a [u8]>) {
    let start = out.text.len();
    let mut positive_name = None;
    if opt.short_name != 0 {
        let short = [b'-', opt.short_name];
        out.add(&short[usize::from(opt.has(PARSE_OPT_NODASH))..]);
    }
    if let Some(long_name) = opt.long_name {
        if opt.short_name != 0 {
            out.add(b", ");
        }
        if !opt.has(PARSE_OPT_NONEG) {
            positive_name = long_name.strip_prefix(b"no-");
        }
        let plain = opt.has(PARSE_OPT_NONEG) || positive_name.is_some();
        out.add([if plain { &b"--"[..] } else { b"--[no-]" }, long_name].concat());
    }
    let mut width = out.text.len() - start;
    if matches!(opt.kind, Kind::Number(_)) {
        let text = gettext(b"-NUM");
        out.add(&text);
        width += utf8_strwidth(&text) as usize;
    }
    if opt.has(PARSE_OPT_LITERAL_ARGHELP) || !opt.has(PARSE_OPT_NOARG) {
        width += usage_argh(opt, out);
    }
    (width, positive_name)
}

fn usage_print_option(opt: &Opt<'_>, all_opts: &[Opt<'_>], full: bool, need_newline: &mut bool, out: &mut Writes) {
    let is_subcommand = matches!(opt.kind, Kind::Subcommand { .. });
    if is_subcommand && opt.help.is_none() || !full && opt.has(PARSE_OPT_HIDDEN) {
        return;
    }
    if matches!(opt.kind, Kind::Group) {
        out.add(b"\n");
        *need_newline = false;
        if !opt.help_text().is_empty() {
            out.add(xstrfmt!("{}\n", b(&gettext(opt.help_text()))));
        }
        return;
    }
    if std::mem::take(need_newline) {
        out.add(b"\n");
    }

    out.add(USAGE_INDENT);
    let mut pos = USAGE_INDENT.len();
    let mut positive_name = None;
    if is_subcommand {
        out.add(opt.long());
        pos += opt.long().len();
    } else {
        let (width, positive) = usage_print_flag(opt, out);
        pos += width;
        positive_name = positive;
    }

    if let Kind::Alias(source) = opt.kind {
        usage_padding(out, pos);
        out.add(tr!("alias of --{}", b(source)).0);
        out.add(b"\n");
        return;
    }

    for line in gettext(opt.help_text()).split_inclusive(|&c| c == b'\n') {
        usage_padding(out, pos);
        out.add(line);
        pos = 0;
    }
    out.add(b"\n");

    if let Some(name) = positive_name {
        if all_opts.iter().any(|o| o.long_name == Some(name)) {
            return;
        }
        out.add(USAGE_INDENT);
        out.add(xstrfmt!("--{}", b(name)));
        usage_padding(out, USAGE_INDENT.len() + 2 + name.len());
        out.add(tr!("opposite of --no-{}", b(name)).0);
        out.add(b"\n");
    }
}

fn format_usage(usage: &[&[u8]], opts: &[Opt<'_>], full: bool, shell_eval: bool) -> Writes {
    let mut out = Writes::default();
    if shell_eval {
        out.add(b"cat <<\\EOF\n");
    }
    // Assuming that the translation has "%s" once, its length is that of the
    // "usage: " part.
    let usage_len = tr!("usage: {}", "").0.len();
    let mut first = true;
    let mut saw_empty_line = false;
    for str in usage {
        let str = gettext(str);
        saw_empty_line |= str.is_empty();
        for (j, line) in str.split(|&c| c == b'\n').enumerate() {
            if saw_empty_line {
                if !line.is_empty() {
                    out.add(tr!("    {}", b(line)).0);
                }
            } else if j > 0 {
                out.add(tr!("{:2$}{}", "", b(line), usage_len).0);
            } else if first {
                out.add(tr!("usage: {}", b(line)).0);
            } else {
                // The colon should align with the one of "usage: ".
                out.add(tr!("   or: {}", b(line)).0);
            }
            out.add(b"\n");
        }
        first = false;
    }
    let mut need_newline = true;
    for opt in opts {
        usage_print_option(opt, opts, full, &mut need_newline, &mut out);
    }
    out.add(b"\n");
    if shell_eval {
        out.add(b"EOF\nexit 0\n");
    }
    out
}

/// `ctx_flags` is `None` outside of a parse.
fn usage_with_options_internal(
    ctx_flags: Option<u32>,
    usage: &[&[u8]],
    opts: &[Opt<'_>],
    full: bool,
    err: bool,
) -> ParseOptResult {
    parse_options_check_harder(opts);
    if !usage.is_empty() {
        let shell_eval = !err && ctx_flags.unwrap_or(0) & PARSE_OPT_SHELL_EVAL != 0;
        let text = format_usage(usage, opts, full, shell_eval);
        if err {
            text.to_stderr();
        } else {
            stdio::stdout().write(&text.text);
        }
    }
    if err { ParseOptResult::HelpError } else { ParseOptResult::Help }
}

fn usage_with_options_outside(usage: &[impl AsRef<[u8]>], options: &[Opt<'_>], full: bool, err: bool) {
    let usage: Vec<&[u8]> = usage.iter().map(AsRef::as_ref).collect();
    usage_with_options_internal(None, &usage, options, full, err);
}

/// Prints the usage to standard error and exits with 129.
pub fn usage_with_options(usage: &[impl AsRef<[u8]>], options: &[Opt<'_>]) -> ! {
    usage_with_options_outside(usage, options, false, true);
    stdio::exit(129)
}

/// Answers a lone `-h`, `--help-all` or completion request; `args` includes
/// the program name. Only needed before [`parse_options`] can run.
pub fn show_usage_with_options_if_asked(args: &[Vec<u8>], usage: &[impl AsRef<[u8]>], options: &[Opt<'_>]) {
    let [_, arg] = args else {
        return;
    };
    match &arg[..] {
        b"-h" => usage_with_options_outside(usage, options, false, false),
        b"--help-all" => usage_with_options_outside(usage, options, true, false),
        b"--git-completion-helper" => {
            show_gitcomp(options, false);
        }
        b"--git-completion-helper-all" => {
            show_gitcomp(options, true);
        }
        _ => return,
    }
    stdio::exit(0)
}

/// `usage_msg_opt()` and `usage_msg_optf()`; call with `tr!()`.
pub fn usage_msg_opt(msg: impl fmt::Display, usage: &[impl AsRef<[u8]>], options: &[Opt<'_>]) -> ! {
    die_message!("{}\n", msg); // The extra \n is intentional.
    usage_with_options(usage, options)
}

/// `die_for_incompatible_opt2()` to `die_for_incompatible_opt4()`.
pub fn die_for_incompatible_opts(opts: &[(bool, &str)]) {
    assert!(opts.len() <= 4, "at most four options are supported");
    let given: Vec<&str> = opts.iter().filter(|(given, _)| *given).map(|(_, name)| *name).collect();
    match given[..] {
        [a, b, c, d] => die!("options '{a}', '{b}', '{c}', and '{d}' cannot be used together"),
        [a, b, c] => die!("options '{a}', '{b}', and '{c}' cannot be used together"),
        [a, b] => die!("options '{a}' and '{b}' cannot be used together"),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<Vec<u8>> {
        words.iter().map(|w| w.as_bytes().to_vec()).collect()
    }

    /// Parses `words` after a program name and returns what is left.
    fn parse(words: &[&str], options: &[Opt<'_>], flags: u32) -> Vec<String> {
        let mut args = argv(&[&["prog"], words].concat());
        let n = parse_options(&mut args, Some(b"sub/"), options, &["prog"], flags);
        assert_eq!(n, args.len());
        args.into_iter().map(|a| String::from_utf8(a).unwrap()).collect()
    }

    /// Runs one step, for results that parse_options() exits on.
    fn step(words: &[&str], options: &[Opt<'_>], flags: u32) -> ParseOptResult {
        let mut ctx = parse_options_start(argv(&[&["prog"], words].concat()), None, options, flags);
        parse_options_step(&mut ctx, options, &["prog"])
    }

    fn usage(options: &[Opt<'_>], full: bool, shell_eval: bool) -> String {
        String::from_utf8(format_usage(&[b"a [b]\n  [c]", b"d", b"", b"text\n\nmore"], options, full, shell_eval).text)
            .unwrap()
    }

    #[test]
    fn options_share_variables_and_apply_in_order() {
        let (n, name) = (Cell::new(5i32), RefCell::new(None));
        let options = [
            opt_integer(b'n', "num", &n, ""),
            opt_countup(b'v', "", &n, ""),
            opt_bit(0, "four", &n, "", 4),
            opt_bitop(0, "op", &n, "", 0x10, 0x3),
            opt_string(b's', "str", &name, "x", ""),
        ];
        assert_eq!(parse(&["-vv", "a", "-n2", "-v", "b"], &options, 0), ["a", "b"]);
        assert_eq!(n.get(), 3);
        assert_eq!(parse(&["--op", "--four"], &options, 0), [""; 0]);
        assert_eq!(n.get(), 0x14);
        parse(&["-sa", "--str=b", "--str", "c"], &options, 0);
        assert_eq!(name.borrow().as_deref(), Some(&b"c"[..]));
        parse(&["--no-str"], &options, 0);
        assert_eq!(*name.borrow(), None);
    }

    #[test]
    fn plain_struct_fields_can_be_used() {
        #[derive(Default)]
        struct Opts {
            force: bool,
            message: OptString,
            files: Vec<Vec<u8>>,
            tri: Option<bool>,
        }
        let mut o = Opts::default();
        let options = [
            opt_bool(b'f', "force", Cell::from_mut(&mut o.force), ""),
            opt_string(b'm', "", Cell::from_mut(&mut o.message), "", ""),
            opt_strvec(0, "file", Cell::from_mut(&mut o.files), "", ""),
            opt_bool(0, "tri", Cell::from_mut(&mut o.tri), ""),
        ];
        parse(&["-f", "-mhi", "--file=a", "--no-file", "--file=b", "--file=c", "--no-tri"], &options, 0);
        drop(options); // ends the mutable borrows
        assert!(o.force);
        assert_eq!(o.message.as_deref(), Some(&b"hi"[..]));
        assert_eq!(o.files, argv(&["b", "c"]));
        assert_eq!(o.tri, Some(false));
    }

    #[test]
    fn cmdmode_works_with_enums_and_reports_conflicts() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Mode {
            Unset,
            List,
            Delete,
        }
        let mode = Cell::new(Mode::Unset);
        let options = [
            opt_cmdmode(b'l', "list", &mode, "", Mode::List),
            opt_cmdmode(b'd', "delete", &mode, "", Mode::Delete),
            opt_callback(0, "mode", "name", "", |_, _, _| {
                mode.set(Mode::Delete);
                0
            })
            .cmdmode(&mode),
        ];
        assert_eq!(step(&["-l", "--list"], &options, 0), ParseOptResult::Done);
        assert_eq!(mode.replace(Mode::Unset), Mode::List);
        assert_eq!(step(&["-l", "-d"], &options, 0), ParseOptResult::Error);
        mode.set(Mode::Unset);
        assert_eq!(step(&["--list", "--mode=x"], &options, 0), ParseOptResult::Error);
    }

    #[test]
    fn default_arguments() {
        let (s, n) = (RefCell::new(None), Cell::new(0i32));
        let options = [
            opt_string(b'o', "opt", &s, "x", "").flags(PARSE_OPT_OPTARG).defval("dflt"),
            opt_string(b'l', "last", &s, "x", "").flags(PARSE_OPT_LASTARG_DEFAULT).defval("HEAD"),
            opt_integer(b'n', "", &n, "").flags(PARSE_OPT_OPTARG).defval(-1),
        ];
        let get = || String::from_utf8(s.borrow().clone().unwrap()).unwrap();
        assert_eq!(parse(&["-o", "a"], &options, 0), ["a"]);
        assert_eq!(get(), "dflt");
        parse(&["--opt=v"], &options, 0);
        assert_eq!(get(), "v");
        assert_eq!(parse(&["a", "--last"], &options, 0), ["a"]);
        assert_eq!(get(), "HEAD");
        assert_eq!(parse(&["--last", "a"], &options, 0), [""; 0]);
        assert_eq!(get(), "a");
        parse(&["-n"], &options, 0);
        assert_eq!(n.get(), -1);
    }

    #[test]
    fn filenames_get_the_prefix() {
        let file = RefCell::new(None);
        let options = [opt_filename(b'F', "file", &file, "")];
        let get = || file.borrow().clone().map(|f| String::from_utf8(f).unwrap());
        for (arg, expected) in [("-Fa", Some("sub/a")), ("-F-", Some("-")), ("-F/a", Some("/a")), ("--file=", None)] {
            parse(&[arg], &options, 0);
            assert_eq!(get().as_deref(), expected);
        }
        parse(&["-Fa", "-F:(optional)does-not-exist", "--no-file"], &options, 0);
        assert_eq!(get().as_deref(), Some("sub/a"));
    }

    #[test]
    fn low_level_callbacks_consume_arguments() {
        let seen = RefCell::new(Vec::new());
        let options = [opt_lowlevel_callback(0, "info", "a b", "", |ctx, _, arg, unset| {
            bug_on_opt_neg(unset);
            bug_on_opt_arg(arg);
            if ctx.argc() <= 2 {
                return ParseOptResult::Error;
            }
            seen.borrow_mut().extend_from_slice(&ctx.args()[1..3]);
            ctx.advance(2);
            ParseOptResult::Done
        })
        .argh("a,b")
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG)];
        assert_eq!(parse(&["x", "--info", "1", "2", "y"], &options, 0), ["x", "y"]);
        assert_eq!(*seen.borrow(), argv(&["1", "2"]));
        assert_eq!(step(&["--info", "1"], &options, 0), ParseOptResult::Error);
    }

    #[test]
    fn one_shot_leaves_the_arguments_alone() {
        let (n, b) = (Cell::new(0i32), Cell::new(false));
        let options = [opt_integer(b'n', "num", &n, ""), opt_bool(b'b', "", &b, "")];
        let flags = PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_NO_INTERNAL_HELP;
        let mut args = argv(&["x", "--num", "3", "-b", "--other", "-bz"]);
        let mut one = |at| parse_options_one_shot(&mut args, at, None, &options, &[""; 0], flags);
        assert_eq!([one(1), one(3), one(4)], [2, 1, 0]);
        assert_eq!((n.get(), b.get()), (3, true));
        // Known switches of a cluster are removed even in this mode.
        assert_eq!(one(5), 0);
        assert_eq!(args, argv(&["x", "--num", "3", "-b", "--other", "-z"]));
    }

    #[test]
    fn incremental_parsing() {
        let b = Cell::new(false);
        let options = [opt_bool(b'b', "bool", &b, "")];
        let flags = PARSE_OPT_KEEP_DASHDASH | PARSE_OPT_KEEP_ARGV0;
        let mut ctx = parse_options_start(argv(&["prog", "-b", "--rev=1", "x", "--", "y"]), None, &options, flags);
        assert_eq!(parse_options_step(&mut ctx, &options, &["prog"]), ParseOptResult::Unknown);
        assert_eq!(ctx.args()[0], b"--rev=1");
        ctx.advance(1);
        assert_eq!(parse_options_step(&mut ctx, &options, &["prog"]), ParseOptResult::Done);
        assert_eq!(parse_options_end(ctx), argv(&["prog", "x", "--", "y"]));
        assert!(b.get());
    }

    #[test]
    fn common_callbacks() {
        let (v, abbrev, uyn, color) = (Cell::new(0), Cell::new(-1), Cell::new(0), Cell::new(9));
        let (pass, pass_argv) = (RefCell::new(None), RefCell::new(Vec::new()));
        let track = Cell::new('?');
        let commits = RefCell::new(Vec::new());
        let [verbose, quiet] = opt_verbosity(&v);
        let options = [
            verbose,
            quiet,
            opt_abbrev(&abbrev, || 7),
            opt_uyn(0, "uyn", &uyn, ""),
            opt_color(&color, "", |arg| [&b"never"[..], b"always", b"auto"].iter().position(|w| *w == arg)),
            opt_passthru(b'p', "pass", &pass, "x", "", PARSE_OPT_OPTARG),
            opt_passthru_argv(b'P', "", &pass_argv, "x", "", 0),
            opt_callback(b't', "track", "mode", "", parse_opt_tracking_mode(&track, ['n', 'e', 'i']))
                .flags(PARSE_OPT_OPTARG),
            opt_contains("", |arg| {
                commits.borrow_mut().push(arg.to_vec());
                0
            }),
        ];
        parse(&["-qqv"], &options, 0);
        assert_eq!(v.get(), 1);
        parse(&["-qq", "--abbrev=2", "--no-uyn", "--color", "-p3", "-P1", "-P", "2", "-tinherit"], &options, 0);
        assert_eq!((v.get(), abbrev.get(), uyn.get(), color.get(), track.get()), (-2, 4, 2, 1, 'i'));
        assert_eq!(pass.borrow().as_deref(), Some(&b"--pass=3"[..]));
        assert_eq!(*pass_argv.borrow(), argv(&["-P1", "-P2"]));
        parse(&["--abbrev", "--color=auto", "--no-pass", "-t", "--contains", "x", "--contains"], &options, 0);
        assert_eq!((abbrev.get(), color.get(), track.get()), (7, 2, 'e'));
        assert_eq!(pass.borrow().as_deref(), Some(&b"--no-pass"[..]));
        assert_eq!(*commits.borrow(), argv(&["x", "HEAD"]));
        assert_eq!(step(&["--color=x"], &options, 0), ParseOptResult::Error);
    }

    #[test]
    fn usage_text() {
        let (n, s) = (Cell::new(0i32), RefCell::new(None));
        let options = [
            opt_string(0, "a-rather-long-name", &s, "key=value", "one\ntwo"),
            opt_string(b'l', "", &s, "a|b", "literal").flags(PARSE_OPT_OPTARG),
            opt_string(b'o', "", &s, "arg", "").flags(PARSE_OPT_OPTARG),
            opt_bool(b'x', "", &n, "").argh("<y> z").flags(PARSE_OPT_LITERAL_ARGHELP),
            opt_group("Group"),
            opt_bool(0, "no-foo", &n, "drop foo"),
            opt_alias(0, "bar", "no-foo"),
            opt_bool(0, "hid", &n, "").flags(PARSE_OPT_HIDDEN),
        ];
        let expected = "usage: a [b]\n         [c]\n   or: d\n\n    text\n\n    more\n\n\
            \x20   --[no-]a-rather-long-name <key=value>\n\
            \x20                         one\n\
            \x20                         two\n\
            \x20   -l[a|b]               literal\n\
            \x20   -o[<arg>]\n\
            \x20   -x <y> z\n\
            \nGroup\n\
            \x20   --no-foo              drop foo\n\
            \x20   --foo                 opposite of --no-foo\n\
            \x20   --[no-]bar ...        alias of --no-foo\n\n";
        // An empty help text prints no padding.
        assert_eq!(usage(&options, false, false), expected);
        let full = usage(&options, true, true);
        assert!(full.starts_with("cat <<\\EOF\nusage: "));
        assert!(full.ends_with("    --[no-]hid\n\nEOF\nexit 0\n"), "{full}");
    }
}
