# Reproduce the paper's campaign

One command drives every measurement in the paper: the correctness gate,
the 58-cell coverage matrix, the on-board software baseline, key
generation, the throughput sweep, the assurance audit and one rotation.

## Boards

Two AUP-ZU3 boards, each with the bitstream, `atend` built, and the worker
service running:

```
sudo systemctl start atend-worker      # loads the bitstream, then listens on 9201
```

## Run

From the orchestrator host, with `atend` built:

```
./target/release/atend campaign --workers aup1=<aup1-ip>:9201,aup2=<aup2-ip>:9201 --reps 3
```

Add `--bringup` to build and start the workers from the orchestrator over
SSH, or `--quick` for a short check. The run writes
`aten_campaign_<UTC stamp>/` with one CSV per experiment, in the same form as
`results/aten_campaign_20260915T232450Z/`.

## Energy

Energy is computed as E = N · P · T for N nodes. P defaults to the per-node
figure used in the paper; set `ATEN_WATTS` to your own meter reading.

## What to compare

| File | Paper |
|---|---|
| `coverage.csv` | Table IV, 348 of 348 cells |
| `keygen.csv` | Fig. 3 and Fig. 4a |
| `throughput.csv` | Fig. 4b |
| `rotation.csv` | Rotation gap |
| `assurance.csv` | Cross-node audit |
| `baseline.csv` | Fabric against the board's ARM cores |
