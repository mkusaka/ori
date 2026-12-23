# What the targets of fuzz.py damage: the repositories of the damaged cases and some more.
. "$CASES/damaged.setup"
git -C graph.git commit-graph write --reachable --changed-paths --split=replace
for i in 4 5; do grow graph $i && git -C graph.git commit-graph write --reachable --changed-paths --split=no-merge; done
copy single && for i in 1 2 3 4; do git -C single.git update-ref refs/heads/m$i $(git -C single.git commit-tree -p main -p side -p main~$i -m $i v1^{tree}); done
git -C single.git commit-graph write --reachable --changed-paths
git -C single.git repack -q -adb && git -C single.git config pack.writeBitmapLookupTable true
copy lookup && git -C lookup.git config pack.writeBitmapLookupTable true
git -C lookup.git config bitmapPseudoMerge.all.pattern refs/ && git -C lookup.git config bitmapPseudoMerge.all.threshold now
git -C lookup.git config bitmapPseudoMerge.all.stableThreshold never
for i in 1 2 3 4 5 6; do git -C lookup.git update-ref refs/heads/m$i $(git -C lookup.git commit-tree -p main~$((i % 3)) -m $i v1^{tree}); done
git -C lookup.git repack -q -adb
copy packed && for i in 1 2 3 4 5 6 7 8 9; do git -C packed.git update-ref refs/heads/a/$i main~$((i % 5)); git -C packed.git tag -m $i t$i main~$((i % 4)); done
git -C packed.git pack-refs --all --prune
git -C table.git config core.logAllRefUpdates always
for i in 1 2 3 4 5 6 7 8 9; do git -C table.git update-ref -m "$i" refs/heads/b$i main~$((i % 5)); done
git -C table.git pack-refs --all
for i in 1 2 3; do git -C table.git -c reftable.autoCompaction=false update-ref -m "new $i" refs/heads/n$i main~$i; done
git pack-objects --all --stdout </dev/null >../home/ref.pack
git -C pack.git pack-objects --all --stdout --delta-base-offset </dev/null >../home/ofs.pack
git clone -q --template= . tree && git -C tree config maintenance.auto false
(cd tree && mkdir -p a/b c && echo 1 >a/b/1 && echo 2 >a/2 && echo 3 >c/3 && git add . && git commit -q -m more && echo 4 >new && git add -N new &&
	git update-index --assume-unchanged numbers && git update-index --index-version 4 && git update-index --untracked-cache && git status >/dev/null)
chmod -R u+w *.git tree/.git
