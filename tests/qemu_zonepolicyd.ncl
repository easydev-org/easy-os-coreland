# Minimal system for the resident zone-policy daemon (P1).
# zonepolicyd reads ZONEPOLICY=... and reconciles the workload through zoned.
let platformd = import "../platformd/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let zoned = import "../zoned/service.ncl" in
let zonepolicyd = import "../tests/zonepolicyd/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    timerd.apply {},
    zoned.apply { deps = ["platformd"] },
    zonepolicyd.apply {
      deps = ["zoned"],
      env = [ "ZONEPOLICY=name=timerd;zone=0;desired=2;max_restarts=1;quota=2" ],
    },
  ],
}
