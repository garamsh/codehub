#!/bin/sh
# What the replay has a check call in place of `make -f Makefile`: the targets of "$@" that the
# Makefile of the commit at hand has, an old commit lacking some. A check of the repository itself
# keeps failing on a target that is gone. With none of them there it does nothing and succeeds,
# and the replay records the check as having had nothing to run (replay/src/targets.rs).
present=
for target in "$@"; do
  if grep -qE "^$target:([^=]|\$)" Makefile; then
    present="$present $target"
  else
    echo "replay: no target $target at this commit"
  fi
done
[ -n "$present" ] || exit 0
# shellcheck disable=SC2086 # one word a target
exec make -f Makefile $present
