# Baselines for the comparison table — three rungs, same frozen instantiation

## 1. on-board software (automatic, inside the campaign)
Phase 2b runs the SAME signature twice on the same board: once through the
fabric, once computed by that board's own ARM in software (op "sign_sw").
  -> baseline.csv : scheme,w,h,op,fabric_ms,software_ms,speedup,worker
This is the accelerator's same-platform denominator: identical instantiation,
identical job list, identical board. No cross-platform caveats.

## 2. cold dispatch (one short experiment, run once)
The published pair prototype paid a fresh process + driver import + full
bitstream download PER four-job batch. cold_sign.py executes one signature's
job list that way, so the signing ladder gets the same cold rung the keygen
ladder already has.

  # ON THE BOARD (the worker must release the PL):
  sudo systemctl stop atend-worker
  cd ~/atend
  sudo -E /usr/local/share/pynq-venv/bin/python3 cold_sign.py --w 2 --h 6 --batches 4
  # then, for a fully measured figure (35 batches, a few minutes):
  sudo -E /usr/local/share/pynq-venv/bin/python3 cold_sign.py --w 2 --h 6
  sudo systemctl start atend-worker

--batches N measures N batches and labels the full-signature number PROJECTED.
Omit it and nothing is projected. The script prints energy at 9.1 W.

## 3. published work (context only)
A table of device / scheme / parameter set / reported time, with the caveat
that most published figures are KERNEL latencies while ours are SERVICE
latencies including orchestration — which is the gap the paper is about.
