# The start-up file ($BASH_ENV) of the shell that runs an official script. It
# reports the end of each test to run.py and waits until the state is recorded.
# The scripts and test-lib.sh stay as they are: once test-lib.sh has defined
# its functions, two of them are wrapped in memory.

# sh is bash in POSIX mode, which ignores $BASH_ENV. The scripts that need full
# bash start it themselves; then this is not done again.
if test -z "$ORI_STATE_POSIX"
then
	set -o posix
	export ORI_STATE_POSIX=1
fi

ori_state_report () {
	{
		echo "$1" >"$ORI_STATE_PIPE" &&
		read -r ori_state_reply <"$ORI_STATE_PIPE.reply"
	} 2>/dev/null
}

ori_state_wrap () {
	if test "${0##*/}" != "$ORI_STATE_SCRIPT"
	then
		# another bash script that a test starts
		trap - DEBUG
		set +T
	elif declare -F test_done >/dev/null
	then
		trap - DEBUG
		set +T
		eval "ori_state_$(declare -f test_finish_)"
		eval "ori_state_$(declare -f test_done)"
		test_finish_ () {
			ori_state_test_finish_
			ori_state_report "$test_count"
		}
		test_done () {
			ori_state_report done
			ori_state_test_done
		}
	fi
}

set -T
trap ori_state_wrap DEBUG
