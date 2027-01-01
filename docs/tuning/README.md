# Tuning reports

Undervolting and memory overclocking are not free. This directory is where we
record what actually held up on real cards, so nobody has to take a number on
trust.

**The numbers do not transfer.** Every die has its own voltage/frequency curve.
`-80 mV` that survives a week on one R9700 will corrupt results on another. What
transfers is the method — and an honest error count.

## Running it

```sh
# smoke test
./docs/tuning/verify.sh -m ~/models/<model>.gguf -r 3 -d Vulkan0

# the real thing: one card, two minutes
./docs/tuning/verify.sh -m ~/models/<model>.gguf -t 2 -d Vulkan0 -o docs/tuning/reports/$(date +%F)-<name>.md
```

On a multi-GPU rig this tests **one card at a time**. `--device Vulkan0` picks
one; the default lets llama.cpp choose, which tells you nothing about the other
two. `llama-perplexity --list-devices` shows what your build exposes.

## The method

Work down in `-20 mV` steps from your current setting and verify at every rung.

1. `gpu-tune apply <profile> --dry-run` — check the plan, then apply it.
2. `docs/tuning/verify.sh -m <model.gguf>` — compute canary, ~10 runs.
3. Step `uv_mv` down by 20 and repeat from 2.
4. Stop at the first rung that fails verification. The rung above it is your
   card's limit.
5. Record the report. `verify.sh -o docs/tuning/reports/<name>.md` appends the
   block for you.

Memory clock is its own ladder. Test it on its own first, at a fixed core
undervolt, because the two failure modes are independent.

## Why perplexity, and why twice

`llama-perplexity` is teacher-forced and deterministic: the same model, same
corpus, same build must produce a bit-identical PPL, every run. It is a real
compute workload with a checkable answer, so it doubles as the load. A single
flipped bit anywhere in a matmul moves that number.

Sampling and `temperature` noise are bounded and expected — that is a different
thing entirely from the GPU computing a different answer for identical input.
This canary tests the second one.

## What counts as an error

Lead with this. A speedup without an error count is the thing skeptics are
right to reject.

| signal | what it means |
|---|---|
| PPL drift between identical runs | compute fault — the dangerous one |
| `amdgpu` ring timeout / reset in `dmesg` | fault loud enough to be logged |
| artifacts, hangs, driver resets | fault louder still |
| 0 errors over N hours of mixed load | the only evidence worth publishing |

Zero is a result. Write it down, with the duration.

## How much a clean run proves

Little. A perplexity pass is a coarse detector: it will show a systematic error
and nothing else. The measured error rates on RDNA 4 are 1 per ~470,000 kernel
steps at 0 mV and 1 per ~1,000–15,000 at -35 to -70 mV
([address-flip-test](https://git.stilldeadco.de/hero/address-flip-test)). A
two-minute canary cannot find a fault at that rate, and a clean result from one
is not evidence of stability.

`address-flip-test` is the tool built for this: it repeats four matrix kernels
over identical input and counts wrong sums and wrong addresses directly, so it
finds the fault in seconds at an undervolt. Use it to find the limit,
`verify.sh` to confirm the setting you settled on survives real work.

What the address-flip numbers mean in practice, from the report in
`reports/2026-12-30-r9700-triple.md`: `-75 mV` bought ~150 MHz at the same
210 W power limit and cost one silent wrong matmul every 13–20 seconds of
sustained load, on cards that were clean for 2.4 million steps at 0 mV.

## Report fields

`TEMPLATE.md` is the form. Evidence first, speedup last — deliberately.

A report with a tok/s number and no verify result on the same page is not a
data point, it is an advertisement.

## Baseline note

`corpus.txt` is committed and frozen. Its sha256 appears in every report block,
because a different corpus would produce a different PPL and make results
incomparable. Do not edit it; if it must change, re-baseline everything.
