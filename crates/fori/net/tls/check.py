"""Check both sides of the licence boundary from the fori workspace."""
import subprocess


PERMISSIVE = {
    'MIT', 'ISC', 'BSD-3-Clause', 'MIT/Apache-2.0', 'MIT OR Apache-2.0',
    'Apache-2.0 OR MIT', 'Apache-2.0 OR ISC OR MIT',
    'Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT',
}


def tree(target, *args):
    command = ['cargo', 'tree', '--locked', '--target', target, '-e', 'normal,build',
               '--prefix', 'none', '-f', '{p}|{l}', *args]
    for line in subprocess.check_output(command, text=True).splitlines():
        package, license = line.removesuffix(' (*)').rsplit('|', 1)
        yield package, license


for target in ('aarch64-apple-darwin', 'aarch64-unknown-linux-gnu', 'x86_64-unknown-linux-gnu'):
    packages = set(tree(target, '--manifest-path', 'net/tls/Cargo.toml'))
    provider = ('ring v0.17.14', 'Apache-2.0 AND ISC')
    if provider not in packages:
        raise SystemExit('Review changed TLS provider and notices')
    for package, license in packages - {provider}:
        if license not in PERMISSIVE or (' (' in package and not package.startswith('fori-tls ')):
            raise SystemExit(f'Unexpected TLS dependency: {package}: {license}')
    for package, license in tree(target, '-p', 'fori-net', '--features', 'plain-http'):
        if package.startswith(('ring ', 'rustls ', 'fori-tls ')):
            raise SystemExit(f'TLS dependency in HTTP engine: {package}')
    print(target, len(packages), 'TLS packages checked including build dependencies')
