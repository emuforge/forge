#!/usr/bin/env bash
# Defines `retry`, which runs a command again when it fails, for scripts to source:
#   . release/retry.sh; retry COMMAND [ARGUMENT...]
# It waits 10, 20, 40 and 80 seconds between its 5 tries, and then gives the command's own failure.
#
# It is only for what fetches something and can be done twice. A build, a test or a check that
# fails is a fault, and running it again would hide that.
retry() {
  local tries=5 wait=${RETRY_WAIT:-10} n code
  for ((n = 1; ; n++)); do
    code=0
    "$@" || code=$?
    if ((code == 0)); then return 0; fi
    if ((n == tries)); then
      echo "retry: $1 failed $n times, the last time with $code" >&2
      return "$code"
    fi
    echo "retry: $1 failed with $code (try $n of $tries), and is run again in $wait s" >&2
    sleep "$wait"
    wait=$((wait * 2))
  done
}
