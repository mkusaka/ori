//! The macro behind the messages of `gitcore`.
//!
//! A translation has text of its own and may use the arguments in another
//! order, which `format_args!()` does not allow. [`message!`] therefore turns a
//! format into its text, with [`ARG`] in place of every argument, and one
//! `format_args!()` for each argument.

mod formats;

use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};

/// Stands for an argument in the text. `gitcore::gettext` relies on it.
const ARG: char = '\u{1}';

type Error = (Span, String);

/// `message!((function) (leading arguments,) (type of the message) "format", arguments...)`
/// calls `function(leading arguments, &type { text, format, args })`. The arguments are
/// evaluated once and in order, like those of `format_args!()`. With several
/// formats, the function gets a message for each; together they have to use all
/// arguments.
///
/// Each argument has to be one token tree, as an `expr` of `macro_rules!` is.
#[proc_macro]
pub fn message(input: TokenStream) -> TokenStream {
    or_error(expand(input))
}

/// The format of C for the literal format of a macro, as in the field `format`
/// of [`message!`].
#[proc_macro]
pub fn c_format(input: TokenStream) -> TokenStream {
    let token = input.into_iter().next().ok_or((Span::call_site(), "a format is missing".to_owned()));
    or_error(token.and_then(|token| {
        let format = Format::parse(&token)?;
        let text = format.split(|_| Ok(()))?;
        Ok(TokenTree::Literal(Literal::string(&format.in_c(&text))).into())
    }))
}

fn or_error(result: Result<TokenStream, Error>) -> TokenStream {
    result.unwrap_or_else(|(span, text)| {
        let mut out = TokenStream::new();
        let mut error = [
            TokenTree::Ident(Ident::new("compile_error", span)),
            Punct::new('!', Spacing::Alone).into(),
            group(Delimiter::Brace, [Literal::string(&text).into()]),
        ];
        error.iter_mut().for_each(|t| t.set_span(span));
        out.extend(error);
        out
    })
}

fn group(delimiter: Delimiter, tokens: impl IntoIterator<Item = TokenTree>) -> TokenTree {
    Group::new(delimiter, tokens.into_iter().collect()).into()
}

fn parens(tokens: impl IntoIterator<Item = TokenTree>) -> TokenTree {
    group(Delimiter::Parenthesis, tokens)
}

fn punct(c: char) -> TokenTree {
    Punct::new(c, Spacing::Alone).into()
}

/// The content of the invisible group around a fragment of `macro_rules!`.
fn unwrap(token: &TokenTree) -> Vec<TokenTree> {
    match token {
        TokenTree::Group(g) if g.delimiter() == Delimiter::None => {
            let inner: Vec<TokenTree> = g.stream().into_iter().collect();
            if let [one] = &inner[..] { unwrap(one) } else { inner }
        }
        _ => vec![token.clone()],
    }
}

/// The name in `name = value`, and the value.
fn named(arg: &TokenTree) -> (Option<String>, TokenTree) {
    let tokens = unwrap(arg);
    if let [TokenTree::Ident(name), TokenTree::Punct(eq), value @ ..] = &tokens[..] {
        if eq.as_char() == '=' && eq.spacing() == Spacing::Alone && !value.is_empty() {
            return (Some(name.to_string()), group(Delimiter::None, value.iter().cloned()));
        }
    }
    (None, arg.clone())
}

struct Format {
    value: String,
    span: Span,
}

impl Format {
    fn parse(token: &TokenTree) -> Result<Format, Error> {
        let error = |text: &str| Err((token.span(), text.to_owned()));
        let [TokenTree::Literal(literal)] = &unwrap(token)[..] else {
            return error("the format has to be a string literal");
        };
        match unescape(&literal.to_string()) {
            None => error("the format has to be a plain string literal"),
            Some(value) if value.contains(ARG) => error("the format has the character that stands for arguments"),
            Some(value) => Ok(Format { value, span: literal.span() }),
        }
    }

    /// The text; `arg` gets what is between the braces of each argument.
    fn split(&self, mut arg: impl FnMut(&str) -> Result<(), Error>) -> Result<String, Error> {
        let mut text = String::new();
        let mut rest = &self.value[..];
        while let Some(pos) = rest.find(['{', '}']) {
            text.push_str(&rest[..pos]);
            let brace = &rest[pos..=pos];
            rest = &rest[pos + 1..];
            if let Some(after) = rest.strip_prefix(brace) {
                text.push_str(brace);
                rest = after;
                continue;
            }
            let end = rest.find('}').filter(|_| brace == "{");
            let end = end.ok_or((self.span, "unmatched brace in the format".to_owned()))?;
            arg(&rest[..end])?;
            text.push(ARG);
            rest = &rest[end + 1..];
        }
        text.push_str(rest);
        Ok(text)
    }

    /// The format of upstream for this text, see [`formats`].
    fn in_c(&self, text: &str) -> String {
        let file = self.span.file().replace('\\', "/");
        let local = formats::LOCAL.iter().find(|(name, key, _)| *key == text && file.ends_with(name));
        let found = local.map(|(_, _, format)| *format).or_else(|| {
            formats::FORMATS.binary_search_by_key(&text, |(key, _)| key).ok().map(|i| formats::FORMATS[i].1)
        });
        found.map_or_else(|| text.replace('%', "%%").replace(ARG, "%s"), str::to_owned)
    }
}

struct Args {
    names: Vec<Option<String>>,
    used: Vec<bool>,
    next: usize,
    span: Span,
}

impl Args {
    fn var(&self, i: usize) -> Ident {
        Ident::new(&format!("arg{i}"), Span::mixed_site())
    }

    /// `*argN`, which `format_args!()` takes a reference to again.
    fn use_arg(&mut self, i: usize, out: &mut Vec<TokenTree>) -> Result<(), Error> {
        if i >= self.names.len() {
            return Err((self.span, format!("the format needs argument {i}, which is missing")));
        }
        self.used[i] = true;
        out.extend([punct('*'), self.var(i).into()]);
        Ok(())
    }

    /// Adds `, name = <value>` for a name that the format refers to.
    fn use_name(&mut self, name: &str, out: &mut Vec<TokenTree>) -> Result<(), Error> {
        let name_token = |span| TokenTree::Ident(Ident::new(name, span));
        out.extend([punct(','), name_token(Span::call_site()), punct('=')]);
        match self.names.iter().position(|n| n.as_deref() == Some(name)) {
            Some(i) => self.use_arg(i, out),
            // A variable where the macro is used.
            None => {
                out.push(name_token(self.span));
                Ok(())
            }
        }
    }

    /// `format_args!("{...}", ...)` for what is between two braces.
    fn part(&mut self, inner: &str) -> Result<Vec<TokenTree>, Error> {
        let (arg, spec) = inner.split_once(':').unwrap_or((inner, ""));
        let (arg, spec) = (arg.trim(), spec.trim_end());
        let mut args = Vec::new();
        let mut count = 0;
        let mut new_spec = String::new();

        // The width and the precision can be arguments: `1$`, `name$` or `*`.
        let mut names: Vec<&str> = Vec::new();
        let mut positional = |this: &mut Args, i: usize| {
            args.push(punct(','));
            count += 1;
            this.use_arg(i, &mut args).map(|()| count - 1)
        };
        let mut rest = spec;
        if let Some(pos) = rest.find(".*") {
            let i = self.next;
            self.next += 1;
            let n = positional(self, i)?;
            new_spec = format!("{}.{n}$", &rest[..pos]);
            rest = &rest[pos + 2..];
        }
        while let Some(pos) = rest.find('$') {
            let start = rest[..pos].rfind(|c: char| !c.is_alphanumeric() && c != '_').map_or(0, |p| p + 1);
            // A leading 0 is the flag for padding with zeros.
            let start = start + usize::from(rest[start..pos].len() > 1 && rest[start..].starts_with('0'));
            let name = &rest[start..pos];
            new_spec.push_str(&rest[..start]);
            match name.parse() {
                Ok(i) => new_spec.push_str(&positional(self, i)?.to_string()),
                Err(_) => {
                    new_spec.push_str(name);
                    names.push(name);
                }
            }
            new_spec.push('$');
            rest = &rest[pos + 1..];
        }
        new_spec.push_str(rest);

        let what = if arg.is_empty() {
            let i = self.next;
            self.next += 1;
            positional(self, i)?.to_string()
        } else if let Ok(i) = arg.parse() {
            positional(self, i)?.to_string()
        } else {
            names.push(arg);
            arg.to_owned()
        };
        names.sort_unstable();
        names.dedup();
        for name in names {
            self.use_name(name, &mut args)?;
        }
        let mut format = Literal::string(&format!("{{{what}:{new_spec}}}"));
        format.set_span(self.span);
        let args = [TokenTree::Literal(format)].into_iter().chain(args);
        // By its full path, whatever is in scope there.
        let mut out: Vec<TokenTree> =
            "::core::format_args!".parse::<TokenStream>().expect("tokens").into_iter().collect();
        out.push(parens(args));
        Ok(out)
    }

    /// The text of a format, and its arguments as a list.
    fn split(&mut self, format: &Format) -> Result<(String, Vec<TokenTree>), Error> {
        (self.next, self.span) = (0, format.span);
        let mut parts = Vec::new();
        let text = format.split(|inner| {
            parts.extend(self.part(inner)?);
            parts.push(punct(','));
            Ok(())
        })?;
        Ok((text, parts))
    }
}

fn expand(input: TokenStream) -> Result<TokenStream, Error> {
    let mut input = input.into_iter();
    let mut next = || input.next().ok_or((Span::call_site(), "a format is missing".to_owned()));
    let group_of = |t: TokenTree| match t {
        TokenTree::Group(g) => Ok(g.stream()),
        t => Err((t.span(), "expected a group".to_owned())),
    };
    let (function, leading, message) = (group_of(next()?)?, group_of(next()?)?, group_of(next()?)?);
    let first = next()?;
    let mut input = input.peekable();
    let mut formats = vec![Format::parse(&first)?];
    while let Some(token) = input.next_if(|t| !matches!(t, TokenTree::Punct(_))) {
        formats.push(Format::parse(&token)?);
    }

    // Arguments are separated by commas, with an optional one at the end.
    let mut values = Vec::new();
    let mut names = Vec::new();
    let mut after_comma = false;
    for token in input {
        match &token {
            TokenTree::Punct(p) if p.as_char() == ',' && !after_comma => after_comma = true,
            _ if after_comma => {
                let (name, value) = named(&token);
                names.push(name);
                values.push(value);
                after_comma = false;
            }
            t => return Err((t.span(), "expected a comma and one argument".to_owned())),
        }
    }
    let mut args = Args { used: vec![false; names.len()], names, next: 0, span: Span::call_site() };

    // function(leading, &message { text: "...", format: "...", args: &[...] })
    let ident = |name: &str| TokenTree::Ident(Ident::new(name, Span::call_site()));
    let mut params: Vec<TokenTree> = leading.into_iter().collect();
    for format in formats {
        let (text, parts) = args.split(&format)?;
        let c_format = Literal::string(&format.in_c(&text));
        let fields = [ident("text"), punct(':'), Literal::string(&text).into(), punct(',')];
        let c_fields = [ident("format"), punct(':'), c_format.into(), punct(',')];
        let fields = fields.into_iter().chain(c_fields);
        let list = [ident("args"), punct(':'), punct('&'), group(Delimiter::Bracket, parts)];
        params.push(punct('&'));
        params.extend(message.clone());
        params.extend([group(Delimiter::Brace, fields.chain(list)), punct(',')]);
    }
    if let Some(i) = args.used.iter().position(|used| !used) {
        return Err((values[i].span(), "argument is never used".to_owned()));
    }
    let mut call: Vec<TokenTree> = function.into_iter().collect();
    call.push(parens(params));
    if values.is_empty() {
        return Ok(call.into_iter().collect());
    }

    // match (&a, &b,) { (arg0, arg1,) => call }
    let references = values.into_iter().flat_map(|v| [punct('&'), parens([v]), punct(',')]);
    let variables = (0..args.names.len()).flat_map(|i| [args.var(i).into(), punct(',')]);
    let mut arm = vec![parens(variables), Punct::new('=', Spacing::Joint).into(), punct('>')];
    arm.extend(call);
    Ok([ident("match"), parens(references), group(Delimiter::Brace, arm)].into_iter().collect())
}

/// The value of a string literal as it is written in the source.
fn unescape(source: &str) -> Option<String> {
    if let Some(raw) = source.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        return Some(raw.get(hashes + 1..raw.len() - hashes - 1)?.to_owned());
    }
    let mut rest = source.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    while let Some(pos) = rest.find('\\') {
        out.push_str(&rest[..pos]);
        let escape = rest[pos + 1..].chars().next()?;
        rest = &rest[pos + 1 + escape.len_utf8()..];
        match escape {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            '\\' | '"' | '\'' => out.push(escape),
            'x' => {
                out.push(u8::from_str_radix(rest.get(..2)?, 16).ok()?.into());
                rest = &rest[2..];
            }
            'u' => {
                let (hex, after) = rest.strip_prefix('{')?.split_once('}')?;
                out.push(char::from_u32(u32::from_str_radix(&hex.replace('_', ""), 16).ok()?)?);
                rest = after;
            }
            '\n' => rest = rest.trim_start_matches([' ', '\t', '\n', '\r']),
            _ => return None,
        }
    }
    out.push_str(rest);
    Some(out)
}
