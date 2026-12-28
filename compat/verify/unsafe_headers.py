#!/usr/bin/env python3
"""Compile U16's hand-translated prototypes and Rust constant values against installed headers.

unsafe_review.py pins the Rust extern blocks (including argument types). Opaque
pointers have the platform pointer ABI; the C side retains pointee names and
const qualifiers. The three repr(C) records are also checked field by field.
"""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

from unsafe_review import ROOT, TABLE, main as check_review

C = Path(__file__).with_suffix('.c')
DARWIN = sys.platform == 'darwin'
HTTP = ROOT / 'crates/githttp/src'
FSM = ROOT / 'crates/gitcore/src/fsm_listen_darwin.rs'
ALIASES = {'SSL_OP_NO_SSLV3': 'SSL_OP_NO_SSLv3', 'TLSEXT_NAMETYPE_HOST_NAME': 'TLSEXT_NAMETYPE_host_name',
           'NID_COMMON_NAME': 'NID_commonName', 'NID_SUBJECT_ALT_NAME': 'NID_subject_alt_name',
           'ENCODING_UTF8': 'kCFStringEncodingUTF8', 'EVENT_ID_SINCE_NOW': 'kFSEventStreamEventIdSinceNow'}
SINCE = {'CURLOPT_TCP_KEEPCNT': '080900', 'CURLOPT_UPLOAD_FLAGS': '080d00', 'CURLULFLAG_DRAFT': '080d00',
         'CURLOPT_PROTOCOLS_STR': '075500', 'CURLOPT_REDIR_PROTOCOLS_STR': '075500',
         'CURLH_HEADER': '075300', 'CURLHE_OK': '075300'}


def constants(path):
    for name, expr in re.findall(r'^(?:pub )?const (\w+): (?:u32|u64|c_int|c_long|c_uint|CURLoption|CURLINFO) = (.*);$',
                                 path.read_text(), re.M):
        if path == FSM and not DARWIN:
            continue
        header = ALIASES.get(name, name)
        if path == FSM and name not in ALIASES:
            create = name.startswith('CREATE_FLAG_')
            suffix = name.removeprefix('CREATE_FLAG_').title().replace('_', '')
            header = 'kFSEventStream' + ('CreateFlag' if create else 'EventFlag') + suffix
        expr = 'UINT64MAX' if expr == 'u64::MAX' else expr.replace('_', '')
        if not re.fullmatch(r'[0-9a-fA-Fx +<]+|UINT64MAX', expr):
            sys.exit(f'unhandled Rust expression: {name} = {expr}')
        expr = expr.replace('UINT64MAX', 'UINT64_MAX')
        if name in SINCE:
            yield '#if LIBCURL_VERSION_NUM >= 0x' + SINCE[name]
        yield f'_Static_assert(({header}) == ({expr}), "{name}");'
        if name in SINCE:
            yield '#endif'


def record(path, name, expected):
    source = path.read_text()
    body = re.search(r'#\[repr\(C\)\]\s+struct ' + name + r' \{([^}]+)\}', source)
    if not body or ' '.join(body[1].split()) != expected:
        sys.exit(f'{name} changed; check offsets and field types against the headers')


def callback_types():
    # Unlike the Expat registration functions, setopt is variadic and Rust
    # won't type-check its erased callbacks against the C function typedefs.
    inputs = {
        HTTP / 'curl.rs': [
            'type EasyHeader = unsafe extern "C" fn(*mut CURL, *const c_char, usize, c_uint, c_int, *mut *mut CurlHeader) -> c_int;',
            'type GlobalTrace = unsafe extern "C" fn(*const c_char) -> CURLcode;',
        ],
        HTTP / 'expat.rs': [
            'type Parser = *mut c_void;',
            'type StartHandler = extern "C" fn(*mut c_void, *const c_char, *mut *const c_char);',
            'type EndHandler = extern "C" fn(*mut c_void, *const c_char);',
            'type DataHandler = extern "C" fn(*mut c_void, *const c_char, c_int);',
        ],
        HTTP / 'http.rs': [
            'extern "C" fn write_function(ptr: *const c_char, eltsize: usize, nmemb: usize, slot: *const c_void) -> usize {',
            'extern "C" fn read_function(ptr: *mut c_char, eltsize: usize, nmemb: usize, slot: *const c_void) -> usize {',
            'extern "C" fn seek_function(slot: *const c_void, offset: i64, origin: c_int) -> c_int {',
            'extern "C" fn fwrite_wwwauth(ptr: *const c_char, eltsize: usize, nmemb: usize, _: *const c_void) -> usize {',
            'extern "C" fn curl_trace(_: *mut CURL, kind: curl_infotype, data: *mut c_char, size: usize, _: *mut c_void) -> c_int {',
        ],
        HTTP / 'imap_send.rs': [
            'unsafe extern "C" fn fread_buffer(ptr: *mut c_char, eltsize: usize, nmemb: usize, buffer: *mut c_void) -> usize {',
        ],
        FSM: ['type Callback = unsafe extern "C" fn(*const c_void, *mut c_void, usize, *mut c_void, *const u32, *const u64);'],
    }
    for path, declarations in inputs.items():
        lines = path.read_text().splitlines()
        for declaration in declarations:
            if lines.count(declaration) != 1:
                sys.exit(f'{path}: recheck callback ABI: {declaration}')


# Compare both sides of each hand translation, even when a changed Rust
# declaration has already been accepted into the review table. The C compiler
# separately checks the precise C types against the headers. Opaque pointers
# lose their pointee names on the Rust side; preserve the indirection count.
ABI_CLASSES = {
    'void': 'void',
    'byte': 'u8 Boolean',
    'int': 'i32 c_int int',
    'unsigned': 'u32 c_uint unsigned socklen_t uint32_t CFStringEncoding',
    'long': 'isize c_long long CFIndex',
    'unsigned long': 'usize c_ulong u64 size_t uint64_t',
    'double': 'f64 double',
    '*': ('iconv_t CFStringRef CFAllocatorRef CFArrayRef CFTypeRef FSEventStreamRef '
          'FSEventStreamCallback Callback dispatch_queue_t dispatch_queue_attr_t '
          'dispatch_object_t XML_Parser Parser StartHandler EndHandler DataHandler SSL_verify_cb'),
}
ABI = {name: kind for kind, names in ABI_CLASSES.items() for name in names.split()}
ABI['unsigned long'] = 'unsigned long'
# Rust uses c_int for C enum arguments and results; size is checked in C.
for enum in ('CURLsslset', 'curl_sslbackend', 'CURLUcode', 'CURLUPart', 'CURLHcode', 'CURLcode', 'enum XML_Status', 'enum XML_Error'):
    ABI[enum] = 'int'


def abi_type(ty):
    ty = ty.strip().removeprefix('libc::')
    if '(*' in ty or 'extern "C" fn' in ty:
        return '*'
    if '*' in ty:
        return '*' * ty.count('*')
    if ty not in ABI:
        sys.exit(f'unreviewed ABI type: {ty}')
    return ABI[ty]


def prototypes(source, lines):
    # FN(symbol, result, parameters...). Remove nested callback parameter
    # lists before splitting; the header check still verifies their contents.
    c_types = {}
    for symbol, signature in re.findall(r'\bFN\((\w+),([^;\n]+)\);', source):
        fields = re.sub(r'\(\*\)\([^()]*\)', '*', signature).split(',')
        if fields[1:] == ['void']:
            fields.pop()
        c_types[symbol] = list(map(abi_type, fields))
    # Both const and mutable variants are checked as alternatives in C.
    url_get = re.search(r'__typeof__\(&curl_url_get\),(\w+) \(\*\)\(([^()]*)\)', source)
    c_types['curl_url_get'] = [abi_type(url_get[1]), *map(abi_type, url_get[2].split(','))]
    checked = set()
    for line in lines:
        if not line.startswith('U16\t'):
            continue
        block = json.loads(line.split('\t')[3])
        if 'static environ:' in block:
            if 'static environ: *const *const libc::c_char;' not in block:
                sys.exit('environ must have the char ** ABI')
        for declaration in re.findall(r'\bfn \w+\([^;]+;', block):
            symbol, args, result = re.fullmatch(r'fn (\w+)\((.*)\)(?: -> (.+))?;', declaration, re.S).groups()
            rust = [abi_type(result or 'void')]
            rust.extend(abi_type(arg.split(':', 1)[1]) for arg in args.split(',') if arg.strip())
            if rust != c_types.get(symbol):
                sys.exit(f'{symbol}: Rust ABI {rust} differs from header probe {c_types.get(symbol)}')
            checked.add(symbol)
    # These two use dlsym and are checked by callback_types rather than an extern block.
    unmatched = set(c_types) - checked - {'curl_easy_header', 'curl_global_trace'}
    if unmatched:
        sys.exit(f'header probes without corresponding declarations: {sorted(unmatched)}')
    print(len(checked), 'Rust function declarations matched to C probes')


def main():
    check_review()
    callback_types()
    source = C.read_text()
    prototypes(source, TABLE.read_text().splitlines())
    record(HTTP / 'curl.rs', 'CurlSslBackend', 'id: c_int, name: *const c_char,')
    record(HTTP / 'curl.rs', 'CurlHeader', 'name: *mut c_char, value: *mut c_char, amount: usize, index: usize, origin: c_uint, anchor: *mut c_void,')
    record(FSM, 'FSEventStreamContext', 'version: isize, info: *const c_void, retain: *const c_void, release: Option<unsafe extern "C" fn(*const c_void)>, copy_description: *const c_void,')
    for path in [HTTP / 'curl.rs', HTTP / 'openssl.rs', HTTP / 'expat.rs', FSM]:
        source += '\n'.join(constants(path)) + '\n'
    args = [os.getenv('CC', 'cc'), '-std=c11', '-fsyntax-only', '-x', 'c']
    if DARWIN:
        args.append('-I' + os.getenv('OPENSSL_PREFIX', '/opt/homebrew/opt/openssl@3') + '/include')
    subprocess.run([*args, '-'], input=source, text=True, check=True)
    print('U16 header checks passed:', sys.platform)


if __name__ == '__main__':
    main()
