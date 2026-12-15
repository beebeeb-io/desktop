# dm-206: office helper keep-alive

Probe app (ad-hoc signed test bundle, the real release helper as its XPC service, Mac at load 54-90), helper priority from `ps -o pri=`:
- before (mac/integ-2 sandbox crate + helper): pri 4 at 6 s and 14 s
- after (this branch): pri 37 at 6 s and 14 s; 37 again at 19 min

25 min run (helper held by a probe app, no traffic = an idle editor): helper pid 94313 alive from 21:56:34 to the end (t=1560 s);
`log-show-25min.txt` is `log show` for "beebeeb-office-render" over the run: spawn lines only, no idle-exit line.
`helper_stopped` check: `~/Library/Logs/Beebeeb Test/lifecycle.log`, e.g. `helper_stopped reason=app_closed pid=90602 exit=signal_9`.
Not measured: a full app with a real document (no signed-in GUI session); the probe opens the same service through the same code.
