//! The properties of files for diffs: how to find function names and words, and
//! external commands. Ported from userdiff.c.

use crate::attr::{AttrValue, StaticAttrCheck};
use crate::config::{git_config_bool, git_config_string, parse_config_key};
use crate::cstdlib::StrCase;
use crate::notes_cache::NotesCache;
use crate::read_cache::IndexState;
use crate::regex::{REG_EXTENDED, REG_ICASE, RegMatch, Regex};
use crate::repository::Repository;
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

#[derive(Clone, Default, Debug)]
pub struct UserdiffFuncname {
    pub pattern: Option<Vec<u8>>,
    pub cflags: i32,
}

#[derive(Clone, Default, Debug)]
pub struct ExternalDiff {
    pub cmd: Option<Vec<u8>>,
    pub trust_exit_code: bool,
}

/// `struct userdiff_driver`
#[derive(Clone, Default, Debug)]
pub struct UserdiffDriver {
    pub name: Vec<u8>,
    pub external: ExternalDiff,
    pub algorithm: Option<Vec<u8>>,
    /// -1 if to be guessed from the contents.
    pub binary: i32,
    pub funcname: UserdiffFuncname,
    pub word_regex: Option<Vec<u8>>,
    /// Used instead if the regular expressions support multibyte characters.
    word_regex_multi_byte: Option<Vec<u8>>,
    pub textconv: Option<Vec<u8>>,
    pub textconv_want_cache: bool,
    /// Set by [`userdiff_get_textconv`].
    pub textconv_cache: OnceCell<Rc<RefCell<NotesCache>>>,
}

/// Built-in drivers for various languages, sorted by their names: the patterns
/// of function names and words.
///
/// When writing or updating patterns, assume that the contents these patterns
/// are applied to are syntactically correct.  The patterns can be simple without
/// implementing all syntactical corner cases, as long as they are sufficiently
/// permissive.
#[rustfmt::skip]
const BUILTIN_DRIVERS: &[(&str, &str, &str, i32)] = &[
    (
        "ada",
        concat!(
            "!^(.*[ \t])?(is[ \t]+new|renames|is[ \t]+separate)([ \t].*)?$\n",
            "!^[ \t]*with[ \t].*$\n",
            "^[ \t]*((procedure|function)[ \t]+.*)$\n",
            "^[ \t]*((package|protected|task)[ \t]+.*)$",
        ),
        concat!(
            "[a-zA-Z][a-zA-Z0-9_]*",
            "|[-+]?[0-9][0-9#_.aAbBcCdDeEfF]*([eE][+-]?[0-9_]+)?",
            "|=>|\\.\\.|\\*\\*|:=|/=|>=|<=|<<|>>|<>",
        ),
        REG_EXTENDED | REG_ICASE,
    ),
    (
        "bash",
        concat!(
            // Optional leading indentation
            "^[ \t]*",
            // Start of captured text
            "(",
            "(",
            // POSIX identifier with mandatory parentheses
            "([a-zA-Z_][a-zA-Z0-9_]*[ \t]*\\([ \t]*\\))",
            "|",
            // Bashism identifier with optional parentheses
            "(function[ \t]+[a-zA-Z_][a-zA-Z0-9_]*(([ \t]*\\([ \t]*\\))|([ \t]+)))",
            ")",
            // Everything after the function header is captured
            ".*$",
            // End of captured text
            ")",
        ),
        concat!(
            // Identifiers: variable and function names
            "[a-zA-Z_][a-zA-Z0-9_]*",
            // Shell variables: $VAR, ${VAR}
            "|\\$[a-zA-Z0-9_]+|\\$\\{",
            // Command list separators and redirection operators
            "|\\|\\||&&|<<|>>",
            // Operators ending in '=' (comparison + compound assignment)
            "|==|!=|<=|>=|[-+*/%&|^]=",
            // Additional parameter expansion operators
            "|:=|:-|:\\+|:\\?|##|%%|\\^\\^|,,",
            // Command-line options (to avoid splitting -option)
            "|[-a-zA-Z0-9_]+",
            // Brackets and grouping symbols
            "|\\(|\\)|\\{|\\}|\\[|\\]",
        ),
        REG_EXTENDED,
    ),
    (
        "bibtex",
        "(@[a-zA-Z]{1,}[ \t]*\\{{0,1}[ \t]*[^ \t\"@',\\#}{~%]*).*$",
        "[={}\"]|[^={}\" \t]+",
        REG_EXTENDED,
    ),
    (
        "cpp",
        concat!(
            // Jump targets or access declarations
            "!^[ \t]*[A-Za-z_][A-Za-z_0-9]*:[[:space:]]*($|/[/*])\n",
            // functions/methods, variables, and compounds at top level
            "^((::[[:space:]]*)?[A-Za-z_].*)$",
        ),
        concat!(
            // identifiers and keywords
            "[a-zA-Z_][a-zA-Z0-9_]*",
            // decimal and octal integers as well as floatingpoint numbers
            "|[0-9][0-9.]*([Ee][-+]?[0-9]+)?[fFlLuU]*",
            // hexadecimal and binary integers
            "|0[xXbB][0-9a-fA-F]+[lLuU]*",
            // floatingpoint numbers that begin with a decimal point
            "|\\.[0-9][0-9]*([Ee][-+]?[0-9]+)?[fFlL]?",
            "|[-+*/<>%&^|=!]=|--|\\+\\+|<<=?|>>=?|&&|\\|\\||::|->\\*?|\\.\\*|<=>",
        ),
        REG_EXTENDED,
    ),
    (
        "csharp",
        concat!(
            // Jump over reserved keywords which are illegal method names, but which
            // can be followed by parentheses without special characters in between,
            // making them look like methods.
            "!(^|[ \t]+)",
            // Start of line or whitespace.
            "(do|while|for|foreach|if|else|new|default|return|switch|case|throw",
            "|catch|using|lock|fixed)",
            "([ \t(]+|$)\n",
            // Whitespace, "(", or end of line.
            // Methods/constructors:
            // The strategy is to identify a minimum of two groups (any combination
            // of keywords/type/name) before the opening parenthesis, and without
            // final unexpected characters, normally only used in ordinary statements.
            "^[ \t]*",
            // Remove leading whitespace.
            "(",
            // Start chunk header capture.
            "(",
            // First group.
            "[][[:alnum:]@_.]",
            // Name.
            "(<[][[:alnum:]@_, \t<>]+>)?",
            // Optional generic parameters.
            ")+",
            "([ \t]+",
            // Subsequent groups, prepended with space.
            "([][[:alnum:]@_.](<[][[:alnum:]@_, \t<>]+>)?)+",
            ")+",
            "[ \t]*",
            // Optional space before parameters start.
            "\\(",
            // Start of method parameters.
            "[^;]*",
            // Allow complex parameters, but exclude statements (;).
            ")$\n",
            // Close chunk header capture.
            // Properties:
            // As with methods, expect a minimum of two groups. But, more trivial than
            // methods, the vast majority of properties long enough to be worth
            // showing a chunk header for don't include "=:;,()" on the line they are
            // defined, since they don't have a parameter list.
            "^[ \t]*(",
            "([][[:alnum:]@_.](<[][[:alnum:]@_, \t<>]+>)?)+",
            "([ \t]+",
            "([][[:alnum:]@_.](<[][[:alnum:]@_, \t<>]+>)?)+",
            ")+",
            // Up to here, same as methods regex.
            "[^;=:,()]*",
            // Compared to methods, no parameter list allowed.
            ")$\n",
            // Type definitions
            "^[ \t]*(((static|public|internal|private|protected|new|unsafe|sealed|abstract|partial)[ \t]+)*(class|enum|interface|struct|record)[ \t]+.*)$\n",
            // Namespace
            "^[ \t]*(namespace[ \t]+.*)$",
        ),
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            "|[-+0-9.e]+[fFlL]?|0[xXbB]?[0-9a-fA-F]+[lL]?",
            "|[-+*/<>%&^|=!]=|--|\\+\\+|<<=?|>>=?|&&|\\|\\||::|->",
        ),
        REG_EXTENDED,
    ),
    (
        "css",
        concat!(
            "![:;][[:space:]]*$\n",
            "^[:[@.#]?[_a-z0-9].*$",
        ),
        concat!(
            // This regex comes from W3C CSS specs. Should theoretically also
            // allow ISO 10646 characters U+00A0 and higher,
            // but they are not handled in this regex.
            "-?[_a-zA-Z][-_a-zA-Z0-9]*",
            // identifiers
            "|-?[0-9]+|\\#[0-9a-fA-F]+",
            // numbers
        ),
        REG_EXTENDED | REG_ICASE,
    ),
    (
        "dts",
        concat!(
            "!;\n",
            "!=\n",
            // lines beginning with a word optionally preceded by '&' or the root
            "^[ \t]*((/[ \t]*\\{|&?[a-zA-Z_]).*)",
        ),
        concat!(
            // Property names and math operators
            "[a-zA-Z0-9,._+?#-]+",
            "|[-+*/%&^|!~]|>>|<<|&&|\\|\\|",
        ),
        REG_EXTENDED,
    ),
    (
        "elixir",
        "^[ \t]*((def(macro|module|impl|protocol|p)?|test)[ \t].*)$",
        concat!(
            // Atoms, names, and module attributes
            "[@:]?[a-zA-Z0-9@_?!]+",
            // Numbers with specific base
            "|[-+]?0[xob][0-9a-fA-F]+",
            // Numbers
            "|[-+]?[0-9][0-9_.]*([eE][-+]?[0-9_]+)?",
            // Operators and atoms that represent them
            "|:?(\\+\\+|--|\\.\\.|~~~|<>|\\^\\^\\^|<?\\|>|<<<?|>?>>|<<?~|~>?>|<~>|<=|>=|===?|!==?|=~|&&&?|\\|\\|\\|?|=>|<-|\\\\\\\\|->)",
            // Not real operators, but should be grouped
            "|:?%[A-Za-z0-9_.]\\{\\}?",
        ),
        REG_EXTENDED,
    ),
    (
        "fortran",
        concat!(
            // Don't match comment lines
            "!^([C*]|[ \t]*!)\n",
            // Don't match 'module procedure' lines
            "!^[ \t]*MODULE[ \t]+PROCEDURE[ \t]\n",
            // Program, module, block data
            "^[ \t]*((END[ \t]+)?(PROGRAM|MODULE|BLOCK[ \t]+DATA",
            // Subroutines and functions
            "|([^!'\" \t]+[ \t]+)*(SUBROUTINE|FUNCTION))[ \t]+[A-Z].*)$",
        ),
        concat!(
            "[a-zA-Z][a-zA-Z0-9_]*",
            "|\\.([Ee][Qq]|[Nn][Ee]|[Gg][TtEe]|[Ll][TtEe]|[Tt][Rr][Uu][Ee]|[Ff][Aa][Ll][Ss][Ee]|[Aa][Nn][Dd]|[Oo][Rr]|[Nn]?[Ee][Qq][Vv]|[Nn][Oo][Tt])\\.",
            // numbers and format statements like 2E14.4, or ES12.6, 9X.
            // Don't worry about format statements without leading digits since
            // they would have been matched above as a variable anyway.
            "|[-+]?[0-9.]+([AaIiDdEeFfLlTtXx][Ss]?[-+]?[0-9.]*)?(_[a-zA-Z0-9][a-zA-Z0-9_]*)?",
            "|//|\\*\\*|::|[/<>=]=",
        ),
        REG_EXTENDED | REG_ICASE,
    ),
    (
        "fountain",
        "^((\\.[^.]|(int|ext|est|int\\.?/ext|i/e)[. ]).*)$",
        "[^ \t-]+",
        REG_EXTENDED | REG_ICASE,
    ),
    (
        "golang",
        concat!(
            // Functions
            "^[ \t]*(func[ \t]*.*(\\{[ \t]*)?)\n",
            // Structs and interfaces
            "^[ \t]*(type[ \t].*(struct|interface)[ \t]*(\\{[ \t]*)?)",
        ),
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            "|[-+0-9.eE]+i?|0[xX]?[0-9a-fA-F]+i?",
            "|[-+*/<>%&^|=!:]=|--|\\+\\+|<<=?|>>=?|&\\^=?|&&|\\|\\||<-|\\.{3}",
        ),
        REG_EXTENDED,
    ),
    (
        "html",
        "^[ \t]*(<[Hh][1-6]([ \t].*)?>.*)$",
        "[^<>= \t]+",
        REG_EXTENDED,
    ),
    (
        "ini",
        "^[ \t]*\\[[^]]+\\]",
        "[^ \t]+",
        REG_EXTENDED,
    ),
    (
        "java",
        concat!(
            "!^[ \t]*(catch|do|for|if|instanceof|new|return|switch|throw|while)\n",
            // Class, enum, interface, and record declarations
            "^[ \t]*(([a-z-]+[ \t]+)*(class|enum|interface|record)[ \t]+.*)$\n",
            // Method definitions; note that constructor signatures are not
            // matched because they are indistinguishable from method calls.
            "^[ \t]*(([A-Za-z_<>&][][?&<>.,A-Za-z_0-9]*[ \t]+)+[A-Za-z_][A-Za-z_0-9]*[ \t]*\\([^;]*)$",
        ),
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            "|[-+0-9.e]+[fFlL]?|0[xXbB]?[0-9a-fA-F]+[lL]?",
            "|[-+*/<>%&^|=!]=",
            "|--|\\+\\+|<<=?|>>>?=?|&&|\\|\\|",
        ),
        REG_EXTENDED,
    ),
    (
        "kotlin",
        "^[ \t]*(([a-z]+[ \t]+)*(fun|class|interface)[ \t]+.*)$",
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            // hexadecimal and binary numbers
            "|0[xXbB][0-9a-fA-F_]+[lLuU]*",
            // integers and floats
            "|[0-9][0-9_]*([.][0-9_]*)?([Ee][-+]?[0-9]+)?[fFlLuU]*",
            // floating point numbers beginning with decimal point
            "|[.][0-9][0-9_]*([Ee][-+]?[0-9]+)?[fFlLuU]?",
            // unary and binary operators
            "|[-+*/<>%&^|=!]==?|--|\\+\\+|<<=|>>=|&&|\\|\\||->|\\.\\*|!!|[?:.][.:]",
        ),
        REG_EXTENDED,
    ),
    (
        "markdown",
        "^ {0,3}#{1,6}[ \t].*",
        "[^<>= \t]+",
        REG_EXTENDED,
    ),
    (
        "matlab",
        // Octave pattern is mostly the same as matlab, except that '%%%' and
            // '##' can also be used to begin code sections, in addition to '%%'
            // that is understood by both.
        "^[[:space:]]*((classdef|function)[[:space:]].*)$|^(%%%?|##)[[:space:]].*$",
        "[a-zA-Z_][a-zA-Z0-9_]*|[-+0-9.e]+|[=~<>]=|\\.[*/\\^']|\\|\\||&&",
        REG_EXTENDED,
    ),
    (
        "objc",
        concat!(
            // Negate C statements that can look like functions
            "!^[ \t]*(do|for|if|else|return|switch|while)\n",
            // Objective-C methods
            "^[ \t]*([-+][ \t]*\\([ \t]*[A-Za-z_][A-Za-z_0-9* \t]*\\)[ \t]*[A-Za-z_].*)$\n",
            // C functions
            "^[ \t]*(([A-Za-z_][A-Za-z_0-9]*[ \t]+)+[A-Za-z_][A-Za-z_0-9]*[ \t]*\\([^;]*)$\n",
            // Objective-C class/protocol definitions
            "^(@(implementation|interface|protocol)[ \t].*)$",
        ),
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            "|[-+0-9.e]+[fFlL]?|0[xXbB]?[0-9a-fA-F]+[lL]?",
            "|[-+*/<>%&^|=!]=|--|\\+\\+|<<=?|>>=?|&&|\\|\\||::|->",
        ),
        REG_EXTENDED,
    ),
    (
        "pascal",
        concat!(
            "^(((class[ \t]+)?(procedure|function)|constructor|destructor|interface",
            "|implementation|initialization|finalization)[ \t]*.*)$\n",
            "^(.*=[ \t]*(class|record).*)$",
        ),
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            "|[-+0-9.e]+|0[xXbB]?[0-9a-fA-F]+",
            "|<>|<=|>=|:=|\\.\\.",
        ),
        REG_EXTENDED,
    ),
    (
        "perl",
        concat!(
            "^package .*\n",
            "^sub [[:alnum:]_':]+[ \t]*",
            "(\\([^)]*\\)[ \t]*)?",
            // prototype
            // Attributes.  A regex can't count nested parentheses,
            // so just slurp up whatever we see, taking care not
            // to accept lines like "sub foo; # defined elsewhere".
            // An attribute could contain a semicolon, but at that
            // point it seems reasonable enough to give up.
            "(:[^;#]*)?",
            "(\\{[ \t]*)?",
            // brace can come here or on the next line
            "(#.*)?$\n",
            // comment
            "^(BEGIN|END|INIT|CHECK|UNITCHECK|AUTOLOAD|DESTROY)[ \t]*",
            "(\\{[ \t]*)?",
            // brace can come here or on the next line
            "(#.*)?$\n",
            "^=head[0-9] .*",
        ),
        concat!(
            // POD
            "[[:alpha:]_'][[:alnum:]_']*",
            "|0[xb]?[0-9a-fA-F_]*",
            // taking care not to interpret 3..5 as (3.)(.5)
            "|[0-9a-fA-F_]+(\\.[0-9a-fA-F_]+)?([eE][-+]?[0-9_]+)?",
            "|=>|-[rwxoRWXOezsfdlpSugkbctTBMAC>]|~~|::",
            "|&&=|\\|\\|=|//=|\\*\\*=",
            "|&&|\\|\\||//|\\+\\+|--|\\*\\*|\\.\\.\\.?",
            "|[-+*/%.^&<>=!|]=",
            "|=~|!~",
            "|<<|<>|<=>|>>",
        ),
        REG_EXTENDED,
    ),
    (
        "php",
        concat!(
            "^[\t ]*(((public|protected|private|static|abstract|final)[\t ]+)*function.*)$\n",
            "^[\t ]*((((final|abstract)[\t ]+)?class|enum|interface|trait).*)$",
        ),
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            "|[-+0-9.e]+|0[xXbB]?[0-9a-fA-F]+",
            "|[-+*/<>%&^|=!.]=|--|\\+\\+|<<=?|>>=?|===|&&|\\|\\||::|->",
        ),
        REG_EXTENDED,
    ),
    (
        "python",
        "^[ \t]*((class|(async[ \t]+)?def)[ \t].*)$",
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            "|[-+0-9.e]+[jJlL]?|0[xX]?[0-9a-fA-F]+[lL]?",
            "|[-+*/<>%&^|=!]=|//=?|<<=?|>>=?|\\*\\*=?",
        ),
        REG_EXTENDED,
    ),
    (
        "r",
        "^[ \t]*([a-zA-z][a-zA-Z0-9_.]*[ \t]*(<-|=)[ \t]*function.*)$",
        "[^ \t]+",
        REG_EXTENDED,
    ),
    (
        "ruby",
        "^[ \t]*((class|module|def)[ \t].*)$",
        concat!(
            "(@|@@|\\$)?[a-zA-Z_][a-zA-Z0-9_]*",
            "|[-+0-9.e]+|0[xXbB]?[0-9a-fA-F]+|\\?(\\\\C-)?(\\\\M-)?.",
            "|//=?|[-+*/<>%&^|=!]=|<<=?|>>=?|===|\\.{1,3}|::|[!=]~",
        ),
        REG_EXTENDED,
    ),
    (
        "rust",
        "^[\t ]*((pub(\\([^\\)]+\\))?[\t ]+)?((async|const|unsafe|extern([\t ]+\"[^\"]+\"))[\t ]+)?(struct|enum|union|mod|trait|fn|impl|macro_rules!)[< \t]+[^;]*)$",
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            "|[0-9][0-9_a-fA-Fiosuxz]*(\\.([0-9]*[eE][+-]?)?[0-9_fF]*)?",
            "|[-+*\\/<>%&^|=!:]=|<<=?|>>=?|&&|\\|\\||->|=>|\\.{2}=|\\.{3}|::",
        ),
        REG_EXTENDED,
    ),
    (
        "scheme",
        concat!(
            // An unindented opening parenthesis identifies a top-level
            // expression in all Lisp dialects.
            "^(\\(.*)$\n",
            // For Scheme: a possibly indented left paren followed by a keyword.
            "^[\t ]*(\\(((define|def(struct|syntax|class|method|rules|record|proto|alias)?)[-*/ \t]|(library|module|struct|class)[*+ \t]).*)$\n",
            // For all Lisp dialects: a slightly indented line starting with "(def".
            "^  ?(\\([Dd][Ee][Ff].*)$",
        ),
        concat!(
            // The union of R7RS and Common Lisp symbol syntax: allows arbitrary
            // strings between vertical bars, including any escaped characters.
            "\\|([^|\\\\]|\\\\.)*\\|",
            // All other words should be delimited by spaces or parentheses.
            "|([^][)(}{ \t])+",
        ),
        REG_EXTENDED,
    ),
    (
        "swift",
        "^[ \t]*((@[A-Za-z_][A-Za-z0-9_]*(\\([^()]*\\))?[ \t]+)*([a-z]+[ \t]+)*(func|init|deinit|subscript|class|struct|enum|protocol|extension|actor)[ \t(?!<].*)$",
        concat!(
            "[a-zA-Z_][a-zA-Z0-9_]*",
            // hexadecimal, octal, and binary literals
            "|0[xX][0-9a-fA-F_]+|0[oO][0-7_]+|0[bB][01_]+",
            // integers and floating-point numbers
            "|[0-9][0-9_]*([.][0-9_]+)?([eE][-+]?[0-9]+)?",
            // unary and binary operators
            "|[-+*/%<>=!&|^~?]=|&&|\\|\\||<<=?|>>=?|\\?\\?|\\.\\.[.<]|->",
        ),
        REG_EXTENDED,
    ),
    (
        "tex",
        "^(\\\\((sub)*section|chapter|part)\\*{0,1}\\{.*)$",
        "\\\\[a-zA-Z@]+|\\\\.|([a-zA-Z0-9]|[^\x01-\x7f])+",
        REG_EXTENDED,
    ),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UserdiffDriverType {
    Builtin,
    Custom,
}

struct Drivers {
    custom: Vec<Rc<UserdiffDriver>>,
    builtin: Vec<Rc<UserdiffDriver>>,
}

impl Drivers {
    fn new() -> Drivers {
        let mut builtin: Vec<_> = BUILTIN_DRIVERS
            .iter()
            .map(|&(name, pattern, word_regex, cflags)| {
                let word = format!("{word_regex}|[^[:space:]]");
                let bytes = [word.as_bytes(), b"|[\xc0-\xff][\x80-\xbf]+"].concat();
                Rc::new(UserdiffDriver {
                    name: name.into(),
                    binary: -1,
                    funcname: UserdiffFuncname { pattern: Some(pattern.into()), cflags },
                    word_regex: Some(bytes),
                    word_regex_multi_byte: Some(word.into()),
                    ..UserdiffDriver::default()
                })
            })
            .collect();
        builtin.push(Rc::new(UserdiffDriver { name: b"default".to_vec(), binary: -1, ..UserdiffDriver::default() }));
        Drivers { custom: Vec::new(), builtin }
    }

    /// `userdiff_find_by_namelen()`
    fn find(&mut self, name: &[u8]) -> Option<&mut Rc<UserdiffDriver>> {
        self.custom.iter_mut().chain(&mut self.builtin).find(|drv| drv.name == name)
    }
}

thread_local! {
    static DRIVERS: RefCell<Drivers> = RefCell::new(Drivers::new());
}

fn regexec_supports_multi_byte_chars() -> bool {
    static RESULT: OnceLock<bool> = OnceLock::new();
    *RESULT.get_or_init(|| {
        let not_space = "[^[:space:]]";
        let Ok(re) = Regex::new(not_space.as_bytes(), REG_EXTENDED) else {
            BUG!("invalid regular expression: {}", not_space)
        };
        let mut pmatch = [None];
        re.exec_buf("\u{a3}".as_bytes(), &mut pmatch, 0) && matches!(pmatch, [Some(RegMatch { start: 0, end: 2 })])
    })
}

fn string(field: &mut Option<Vec<u8>>, k: &[u8], v: Option<&[u8]>) -> i32 {
    *field = None;
    git_config_string(field, k, v)
}

/// Reads "diff.<driver>.variable".
pub fn userdiff_config(k: &[u8], v: Option<&[u8]>) -> i32 {
    let Some((Some(name), ty)) = parse_config_key(k, b"diff") else { return 0 };
    DRIVERS.with_borrow_mut(|drivers| {
        if drivers.find(name).is_none() {
            let drv = UserdiffDriver { name: name.to_vec(), binary: -1, ..UserdiffDriver::default() };
            drivers.custom.push(Rc::new(drv));
        }
        let Some(drv) = drivers.find(name) else { return 0 };
        let drv = Rc::make_mut(drv);
        match ty {
            b"funcname" | b"xfuncname" => {
                let ret = string(&mut drv.funcname.pattern, k, v);
                if ret == 0 {
                    drv.funcname.cflags = if ty == b"funcname" { 0 } else { REG_EXTENDED };
                }
                return ret;
            }
            b"binary" if v.is_some_and(|v| v.strcaseeq(b"auto")) => drv.binary = -1,
            b"binary" => drv.binary = i32::from(git_config_bool(k, v)),
            b"command" => return string(&mut drv.external.cmd, k, v),
            b"trustexitcode" => drv.external.trust_exit_code = git_config_bool(k, v),
            b"textconv" => return string(&mut drv.textconv, k, v),
            b"cachetextconv" => drv.textconv_want_cache = git_config_bool(k, v),
            b"wordregex" => return string(&mut drv.word_regex, k, v),
            b"algorithm" => return string(&mut drv.algorithm, k, v),
            _ => {}
        }
        0
    })
}

/// The driver as it is configured so far.
pub fn userdiff_find_by_name(name: &[u8]) -> Option<Rc<UserdiffDriver>> {
    DRIVERS.with_borrow_mut(|drivers| {
        let drv = drivers.find(name)?;
        if drv.word_regex_multi_byte.is_some() {
            let drv = Rc::make_mut(drv);
            let multi_byte = drv.word_regex_multi_byte.take();
            if regexec_supports_multi_byte_chars() {
                drv.word_regex = multi_byte;
            }
        }
        Some(drv.clone())
    })
}

pub fn userdiff_find_by_path(istate: Option<&IndexState>, path: &[u8]) -> Option<Rc<UserdiffDriver>> {
    thread_local! {
        static CHECK: StaticAttrCheck = const { StaticAttrCheck::new(&["diff"]) };
    }
    let builtin = |name: &[u8], binary| {
        Some(Rc::new(UserdiffDriver { name: name.to_vec(), binary, ..UserdiffDriver::default() }))
    };
    let [value] = CHECK.with(|check| check.check(istate, path));
    match value {
        AttrValue::True => builtin(b"diff=true", 0),
        AttrValue::False => builtin(b"!diff", 1),
        AttrValue::Unset => None,
        AttrValue::Value(name) => userdiff_find_by_name(&name),
    }
}

/// Returns the driver if it has textconv enabled at all, and prepares the cache
/// if the results are to be cached.
pub fn userdiff_get_textconv(r: &'static Repository, driver: &Rc<UserdiffDriver>) -> Option<Rc<UserdiffDriver>> {
    let textconv = driver.textconv.as_ref()?;
    if driver.textconv_want_cache && driver.textconv_cache.get().is_none() && r.has_git_dir() {
        let cache = NotesCache::new(r, &[b"textconv/", driver.name.as_slice()].concat(), textconv);
        _ = driver.textconv_cache.set(Rc::new(RefCell::new(cache)));
    }
    Some(driver.clone())
}

/// Calls `f` for all drivers until it returns non-zero.
pub fn for_each_userdiff_driver(f: &mut dyn FnMut(&UserdiffDriver, UserdiffDriverType) -> i32) -> i32 {
    let (custom, builtin) = DRIVERS.with_borrow(|d| (d.custom.clone(), d.builtin.clone()));
    let all = custom.iter().map(|drv| (drv, UserdiffDriverType::Custom));
    let all = all.chain(builtin.iter().map(|drv| (drv, UserdiffDriverType::Builtin)));
    all.map(|(drv, ty)| f(drv, ty)).find(|&ret| ret != 0).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_patterns_compile() {
        for_each_userdiff_driver(&mut |drv, _| {
            // Like xdiff_set_find_func(), without its negation.
            for pattern in drv.funcname.pattern.iter().flat_map(|p| p.split(|&c| c == b'\n')) {
                let pattern = pattern.strip_prefix(b"!").unwrap_or(pattern);
                Regex::new(pattern, drv.funcname.cflags).unwrap();
            }
            for word in [&drv.word_regex_multi_byte].into_iter().flatten() {
                Regex::new(word, REG_EXTENDED).unwrap();
            }
            0
        });
    }

    #[test]
    fn config_overrides_builtin() {
        assert_eq!(userdiff_config(b"diff.python.binary", Some(b"true")), 0);
        assert_eq!(userdiff_config(b"diff.new.wordregex", Some(b"[a-z]")), 0);
        assert_eq!(userdiff_find_by_name(b"python").unwrap().binary, 1);
        let new = userdiff_find_by_name(b"new").unwrap();
        assert_eq!((new.binary, new.word_regex.as_deref()), (-1, Some(&b"[a-z]"[..])));
        assert!(userdiff_find_by_name(b"other").is_none());
    }
}
