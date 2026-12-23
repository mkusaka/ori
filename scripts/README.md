# Scripts of Git

`git-*.sh`, `git-*.perl`, `mergetools/` and `perl/` are unmodified copies from
Git v2.98.0, commit `dec13ab65fd1479d0d70a320aeac692fd289dcf2`. So is
[`templates/`](../templates), the template of new repositories. They are
licensed under the GPL, version 2, as Git is, except for the modules in
`perl/FromCPAN`: these are copies of modules from CPAN that Git includes, under
the same terms as Perl itself.

`git-instaweb.sh` starts a web server for gitweb, which is not included:
`instaweb.gitwebdir` must name a directory with `gitweb.cgi`. The bridges to
other version control systems are out of scope, and so are the modules
`Git::SVN`.

Do not edit them here. `compat/install.sh` replaces the `@PLACEHOLDERS@` as
upstream's `tools/generate-script.sh`, `tools/generate-perl.sh` and
`templates/Makefile` do.
