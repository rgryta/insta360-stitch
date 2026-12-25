"""The training command.

python -m seamnet.train --stage real|synth|mixed --steps N --out /root/seam/runs/<name>
    [--data /root/seam/data/real --splits splits.toml --lens-stats lens_stats.json] [--init checkpoint.pt]

real: the self-supervised loss on the real strips of the train part. synth: the supervised loss on synthetic pairs.
mixed: the sum of the two. --teacher adds a supervised loss on the real strips of the train part with the labels
of `seamnet.teacher`. The command writes `step-<n>.pt`, `log.jsonl` and, at the end, `best.pt`: the checkpoint
with the lowest S1 "all" on synthetic validation pairs that training never uses (made from the part `select`;
the log keys `held_out_real` and `held_out_matched` are the real loss on strips of that part). Give each run the same
`--validation` file: without it, the validation pairs change with the ranges of the generator and the data.
"""

import argparse
import dataclasses
import json
import math
import shutil
from multiprocessing import get_context
from pathlib import Path

import numpy as np
import torch

from .dumps import Dump, load_split
from .losses import augment, consistency, self_supervised, supervised
from .measure import run, s1, stack, to_batch
from .model import SeamNet, SeamNetConfig
from .synth import Pair, SynthRanges, load_pairs, sample_pair, save_pairs
from .teacher import load_labels

# The seeds of the synthetic pairs. Validation: VALIDATION_SEED and up, at most 500. Training: TRAIN_SEED and up.
VALIDATION_SEED = 0
TRAIN_SEED = 1_000_000

_state: tuple[list[Dump], SynthRanges] = ([], SynthRanges())


def _start(data: Path | None, splits: Path, part: str, ranges: SynthRanges) -> None:
    global _state
    _state = (load_split(splits, data, part) if data else [], ranges)


def _pair(seed: int) -> Pair:
    return sample_pair(seed, *_state)


def synthetic(seeds: range, data: Path | None, splits: Path, part: str, ranges: SynthRanges, workers: int) -> list[Pair]:
    """The pairs of the seeds, with the dumps of `part` as bases and masks."""
    if workers == 0:
        _start(data, splits, part, ranges)
        return [_pair(seed) for seed in seeds]
    with get_context("spawn").Pool(workers, _start, (data, splits, part, ranges)) as pool:
        return pool.map(_pair, seeds, chunksize=16)


def real_strips(dumps: list[Dump], limit: int | None = None) -> dict[str, torch.Tensor]:
    """The strips and masks of the dumps as uint8 [N, 544, 64]; `limit`: at most this number, spread evenly."""
    inputs = np.concatenate([np.asarray(d.inputs) for d in dumps])
    masks = np.concatenate([np.broadcast_to(d.masks, (len(d.inputs), *d.masks.shape)) for d in dumps])
    keep = np.arange(len(inputs)) if limit is None else np.unique(np.linspace(0, len(inputs) - 1, limit).astype(int))
    names = ("input_0", "input_1", "mask_0", "mask_1")
    return {name: torch.from_numpy(np.ascontiguousarray(source[keep, lens]))
            for name, (source, lens) in zip(names, ((inputs, 0), (inputs, 1), (masks, 0), (masks, 1)))}


def take(arrays: dict[str, torch.Tensor], count: int, rng: torch.Generator, device: str) -> dict[str, torch.Tensor]:
    index = torch.randint(len(arrays["input_0"]), (count,), generator=rng)
    return to_batch({name: value[index] for name, value in arrays.items()}, device)


def self_loss(model, batch: dict[str, torch.Tensor], info: dict | None = None) -> torch.Tensor:
    flow_f, flow_b = run(model, batch)
    return self_supervised(batch["input_0"], batch["input_1"], batch["mask_0"], batch["mask_1"], flow_f, flow_b, info=info)


def save(path: Path, model: SeamNet, step: int) -> None:
    torch.save({"config": dataclasses.asdict(model.config), "model": model.state_dict(), "step": step}, path)


def load(path: Path, device: str = "cpu") -> SeamNet:
    """The network of a checkpoint."""
    checkpoint = torch.load(path, map_location=device, weights_only=True)
    model = SeamNet(SeamNetConfig(**checkpoint["config"])).to(device)
    model.load_state_dict(checkpoint["model"])
    return model


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--stage", choices=("real", "synth", "mixed"), required=True)
    parser.add_argument("--steps", type=int, required=True)
    parser.add_argument("--batch", type=int, default=16)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--init", type=Path)
    parser.add_argument("--data", type=Path)
    parser.add_argument("--splits", type=Path, default=Path("splits.toml"))
    parser.add_argument("--lens-stats", type=Path)
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--config", default="{}", help="JSON: the fields of SeamNetConfig that are not the default")
    parser.add_argument("--device", default="cuda" if torch.cuda.is_available() else "cpu")
    parser.add_argument("--rate", type=float, default=5e-4)
    parser.add_argument("--real-weight", type=float, default=1.0, help="the weight of the real loss in the stage mixed")
    parser.add_argument("--consistency", type=float, default=0.0,
                        help="the weight of the agreement of the flows under two photometric augmentations")
    parser.add_argument("--ranges", default="{}", help="JSON: the fields of SynthRanges that are not the default "
                        "(after --lens-stats)")
    parser.add_argument("--teacher", type=Path, help="the labels of `seamnet.teacher` for the train dumps: a "
                        "supervised loss on the real strips")
    parser.add_argument("--teacher-weight", type=float, default=1.0, help="the weight of the loss of --teacher")
    parser.add_argument("--synth-pairs", type=int, default=20000)
    parser.add_argument("--validation-pairs", type=int, default=500)
    parser.add_argument("--validation", type=Path, help="the file of the validation pairs: the first run that names "
                        "it makes it, a later run reads it. S1 of two runs can be compared only with the same file")
    parser.add_argument("--evaluate-every", type=int, default=1000)
    parser.add_argument("--workers", type=int, default=10)
    args = parser.parse_args(argv)
    if (args.stage != "synth" or args.teacher) and not args.data:
        parser.error("the stage real or mixed, and --teacher, need --data")
    if not 0 < args.validation_pairs <= 500:
        parser.error("--validation-pairs is 1 to 500")
    args.out.mkdir(parents=True, exist_ok=True)
    device = args.device
    ranges = SynthRanges.from_lens_stats(json.loads(args.lens_stats.read_text())) if args.lens_stats else SynthRanges()
    ranges = dataclasses.replace(ranges, **json.loads(args.ranges))

    # The synthetic pairs are made before the first use of the graphics processor: the workers are new processes.
    if args.validation and args.validation.exists():
        validation = load_pairs(args.validation, part="select")
    else:
        seeds = range(VALIDATION_SEED, VALIDATION_SEED + args.validation_pairs)
        validation = synthetic(seeds, args.data, args.splits, "select", ranges, args.workers)
        if args.validation:
            save_pairs(args.validation, validation, part="select")
    synth = real = held_out = taught = None
    if args.stage != "real":
        seeds = range(TRAIN_SEED, TRAIN_SEED + args.synth_pairs)
        synth = stack(synthetic(seeds, args.data, args.splits, "train", ranges, args.workers))
    if args.stage != "synth":
        real = real_strips(load_split(args.splits, args.data, "train"))
    if args.teacher:
        dumps = load_split(args.splits, args.data, "train")
        taught = real_strips(dumps) | load_labels(args.teacher, dumps)
    if args.data and (held := load_split(args.splits, args.data, "select")):
        held_out = to_batch(real_strips(held, limit=128), device)

    torch.manual_seed(args.seed)
    rng = torch.Generator().manual_seed(args.seed)
    model = load(args.init, device) if args.init else SeamNet(SeamNetConfig(**json.loads(args.config))).to(device)
    optimiser = torch.optim.AdamW(model.parameters(), lr=args.rate, weight_decay=1e-5)
    warm = max(1, args.steps // 50)
    schedule = torch.optim.lr_scheduler.LambdaLR(
        optimiser, lambda step: min((step + 1) / warm, 0.5 * (1 + math.cos(math.pi * min(step / args.steps, 1.0))) + 0.01)
    )
    log, sums = [], {}
    for step in range(1, args.steps + 1):
        model.train()
        losses = {}
        if synth is not None and args.consistency:
            # One flip and swap, two photometric augmentations of it.
            geometry = augment(take(synth, args.batch, rng, device), rng, photometric=False, swap=0.5)
            batch, other = (augment(geometry, rng, flip=0.0) for _ in range(2))
            flows = run(model, batch)
            losses["supervised"] = supervised(*flows, batch)
            losses["consistency"] = consistency(flows, run(model, other))
        elif synth is not None:
            batch = augment(take(synth, args.batch, rng, device), rng, swap=0.5)
            losses["supervised"] = supervised(*run(model, batch), batch)
        if taught is not None:
            batch = augment(take(taught, args.batch, rng, device), rng, swap=0.5)
            losses["teacher"] = supervised(*run(model, batch), batch)
        if real is not None:
            losses["real"] = self_loss(model, augment(take(real, args.batch, rng, device), rng, swap=0.5))
        loss = losses.get("supervised", 0.0) + (args.real_weight if synth is not None else 1.0) * losses.get("real", 0.0)
        loss = loss + args.consistency * losses.get("consistency", 0.0) + args.teacher_weight * losses.get("teacher", 0.0)
        optimiser.zero_grad()
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        optimiser.step()
        schedule.step()
        for name, value in {"loss": loss, **losses}.items():
            sums[name] = sums.get(name, 0.0) + float(value)
        if step % args.evaluate_every == 0 or step == args.steps:
            model.eval()
            count = step - (log[-1]["step"] if log else 0)
            entry = {"step": step, **{name: value / count for name, value in sums.items()}}
            entry["s1"] = {name: None if math.isnan(value) else value for name, value in s1(model, validation).items()}
            if held_out is not None:
                # The share of matched pixels: a run where the flows stop to agree shows here first.
                infos = [{} for _ in range(0, len(held_out["input_0"]), 32)]
                with torch.no_grad():
                    parts = [self_loss(model, {name: value[at : at + 32] for name, value in held_out.items()}, info)
                             for at, info in zip(range(0, len(held_out["input_0"]), 32), infos)]
                entry["held_out_real"] = float(torch.stack(parts).mean())
                entry["held_out_matched"] = sum(info["matched"] for info in infos) / len(infos)
            log.append(entry)
            sums = {}
            with open(args.out / "log.jsonl", "a" if len(log) > 1 else "w") as file:
                file.write(json.dumps(entry) + "\n")
            save(args.out / f"step-{step}.pt", model, step)
            print(json.dumps(entry), flush=True)
    best = min(log, key=lambda entry: math.inf if entry["s1"]["all"] is None else entry["s1"]["all"])
    shutil.copyfile(args.out / f"step-{best['step']}.pt", args.out / "best.pt")
    print(f"best: step {best['step']}, S1 all {best['s1']['all']}")


if __name__ == "__main__":
    main()
