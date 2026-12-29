# Only the supplied filters are shell programs. Route their git commands to this binary.
git () { "$FORI" "$@"; }
map () {
	if test -f "$workdir/map/$1"; then cat "$workdir/map/$1"; else printf '%s\n' "$1"; fi
}
skip_commit () {
	shift
	while test "$#" -ge 2; do map "$2"; shift 2; done
}
if test -n "$tree_filter$index_filter"; then
	GIT_ALLOW_NULL_SHA1=1 "$FORI" read-tree "$GIT_COMMIT" || exit 1
fi
eval "$env_filter" </dev/null >&2 || exit 1
if test -n "$tree_filter"; then
	"$FORI" checkout-index -a -f || exit 1
	eval "$tree_filter" </dev/null >&2 || exit 1
	"$FORI" add -f -A -- . || exit 1
fi
eval "$index_filter" </dev/null >&2 || exit 1
if test -n "$tree_filter$index_filter"; then
	tree=$("$FORI" write-tree) || exit 1
fi
if test -n "$parent_filter"; then
	parentstr=$(printf '%s\n' "$parentstr" | eval "$parent_filter") || exit 1
fi
(eval "$msg_filter") >"$workdir/message" || exit 1
set -f
set -- "$tree" $parentstr
if test -n "$prune" && test $# = 1 && test "$tree" = "$EMPTY_TREE"; then
	:
elif test -n "$prune" && test $# = 3 && test "$tree" = "$("$FORI" rev-parse "$3^{tree}")"; then
	printf '%s\n' "$3"
elif test -n "$commit_filter"; then
	eval "$commit_filter" <"$workdir/message"
else
	"$FORI" commit-tree "$@" <"$workdir/message"
fi
