import json

from seamnet.train import TRAIN_SEED, VALIDATION_SEED, main

TINY = '{"channels": 8, "shifts_near": 8, "aggregation_layers": 2, "trunk": 16, "context": 4}'


def run(out, *more: str) -> list[dict]:
    main(["--stage", "synth", "--batch", "4", "--out", str(out), "--config", TINY, "--device", "cpu",
          "--synth-pairs", "8", "--validation-pairs", "4", "--workers", "0", *more])
    return [json.loads(line) for line in (out / "log.jsonl").read_text().splitlines()]


def test_the_validation_seeds_are_not_training_seeds():
    assert VALIDATION_SEED + 500 <= TRAIN_SEED


def test_a_short_run_lowers_the_supervised_loss(tmp_path):
    log = run(tmp_path, "--steps", "200", "--evaluate-every", "50")
    assert [entry["step"] for entry in log] == [50, 100, 150, 200]
    assert log[-1]["loss"] < 0.7 * log[0]["loss"]
    assert set(log[0]["s1"]) == {"all", "near", "thin", "unseen"}
    best = min(log, key=lambda entry: entry["s1"]["all"])
    names = {path.name for path in tmp_path.iterdir()}
    assert {"best.pt", "log.jsonl", f"step-{best['step']}.pt"} <= names


def test_a_run_whose_last_s1_is_not_a_number_keeps_the_best_step(tmp_path, monkeypatch):
    from seamnet import train

    values = iter([0.5, 0.25, float("nan")])
    monkeypatch.setattr(train, "s1", lambda model, pairs: {"all": next(values)})
    log = run(tmp_path, "--steps", "3", "--evaluate-every", "1")
    assert [entry["s1"]["all"] for entry in log] == [0.5, 0.25, None]
    assert (tmp_path / "best.pt").read_bytes() == (tmp_path / "step-2.pt").read_bytes()


def test_a_run_with_the_same_seed_gives_the_same_log(tmp_path):
    first = run(tmp_path / "a", "--steps", "20", "--evaluate-every", "10", "--seed", "3")
    second = run(tmp_path / "b", "--steps", "20", "--evaluate-every", "10", "--seed", "3")
    other = run(tmp_path / "c", "--steps", "20", "--evaluate-every", "10", "--seed", "4")
    assert first == second != other


def test_a_run_starts_from_a_checkpoint(tmp_path):
    first = run(tmp_path / "a", "--steps", "60", "--evaluate-every", "60")
    again = run(tmp_path / "b", "--steps", "10", "--evaluate-every", "10", "--init", str(tmp_path / "a" / "best.pt"))
    fresh = run(tmp_path / "c", "--steps", "10", "--evaluate-every", "10")
    assert again[0]["loss"] < fresh[0]["loss"] and first[0]["step"] == 60


def test_the_stages_real_and_mixed_use_the_dumps(tmp_path):
    import numpy as np

    from tests.test_dumps import make_dump

    rng = np.random.default_rng(0)
    for clip in ("a", "b", "c"):
        path = make_dump(tmp_path / "data", clip, n=6, belts=1)
        np.save(path / "inputs.npy", rng.integers(0, 255, (6, 2, 544, 64), dtype=np.uint8))
        np.save(path / "masks.npy", np.full((2, 544, 64), 255, np.uint8))
        np.save(path / "belt_masks.npy", np.full((2, 1080, 60), 255, np.uint8))
        np.save(path / "belts.npy", rng.integers(0, 255, (1, 2, 3240, 180), dtype=np.uint8))
    splits = tmp_path / "splits.toml"
    splits.write_text('[occasion.x]\npart = "train"\nclips = ["a.insv"]\n[occasion.y]\npart = "select"\nclips = ["b.insv"]\n'
                      '[occasion.z]\npart = "report"\nclips = ["c.insv"]\n')
    for stage, names in (("real", {"real"}), ("mixed", {"real", "supervised"})):
        out = tmp_path / stage
        main(["--stage", stage, "--steps", "3", "--batch", "2", "--out", str(out), "--config", TINY, "--device", "cpu",
              "--synth-pairs", "2", "--validation-pairs", "2", "--workers", "0", "--evaluate-every", "3",
              "--data", str(tmp_path / "data"), "--splits", str(splits)])
        entry = json.loads((out / "log.jsonl").read_text())
        assert names | {"step", "loss", "s1", "held_out_real", "held_out_matched"} == set(entry), stage
        assert entry["held_out_real"] > 0.0 and entry["real"] > 0.0 and 0.0 <= entry["held_out_matched"] <= 1.0


def test_training_reads_the_train_part_and_validation_the_select_part(tmp_path, monkeypatch):
    import numpy as np

    from seamnet import train
    from tests.test_dumps import make_dump

    for clip, grey in (("a", 10), ("b", 200), ("c", 90)):
        path = make_dump(tmp_path / "data", clip, n=6, belts=1)
        np.save(path / "inputs.npy", np.full((6, 2, 544, 64), grey, np.uint8))
        np.save(path / "masks.npy", np.full((2, 544, 64), 255, np.uint8))
        np.save(path / "belt_masks.npy", np.full((2, 1080, 60), 255, np.uint8))
        np.save(path / "belts.npy", np.full((1, 2, 3240, 180), grey, np.uint8))
    splits = tmp_path / "splits.toml"
    splits.write_text('[occasion.x]\npart = "train"\nclips = ["a.insv"]\n[occasion.y]\npart = "select"\nclips = ["b.insv"]\n'
                      '[occasion.z]\npart = "report"\nclips = ["c.insv"]\n')
    strips, pools, loaded = [], [], []
    real_strips, synthetic, load_split = train.real_strips, train.synthetic, train.load_split

    def spy_split(splits, data, part):
        loaded.append(part)
        return load_split(splits, data, part)

    monkeypatch.setattr(train, "load_split", spy_split)

    def spy_strips(dumps, limit=None):
        strips.append((limit, {d.clip for d in dumps}))
        return real_strips(dumps, limit)

    def spy_synthetic(seeds, data, splits, part, ranges, workers):
        pools.append((seeds[0], part))
        return synthetic(seeds, data, splits, part, ranges, workers)

    monkeypatch.setattr(train, "real_strips", spy_strips)
    monkeypatch.setattr(train, "synthetic", spy_synthetic)
    main(["--stage", "mixed", "--steps", "1", "--batch", "2", "--out", str(tmp_path / "out"), "--config", TINY,
          "--device", "cpu", "--synth-pairs", "2", "--validation-pairs", "2", "--workers", "0",
          "--data", str(tmp_path / "data"), "--splits", str(splits)])
    assert strips == [(None, {"a.insv"}), (128, {"b.insv"})]
    assert pools == [(VALIDATION_SEED, "select"), (TRAIN_SEED, "train")]
    # No call reads the part that is only for the report.
    assert set(loaded) == {"train", "select"}


def test_a_stored_validation_set_is_used_again(tmp_path, monkeypatch):
    # The S1 of two runs can be compared only if the two runs have the same validation pairs. The first run
    # that names the file makes it. A later run reads it, also when its generator ranges are different.
    from seamnet import train
    from seamnet.synth import load_pairs

    stored = tmp_path / "validation.npz"
    # The rate 0 keeps the first weights: the S1 of the two runs is then equal only if the pairs are equal.
    first = run(tmp_path / "a", "--steps", "2", "--evaluate-every", "2", "--rate", "0", "--validation", str(stored))
    assert len(load_pairs(stored)) == 4
    synthetic = train.synthetic

    def no_new_validation(seeds, data, splits, part, ranges, workers):
        assert part != "select", "the stored validation set was not used"
        return synthetic(seeds, data, splits, part, ranges, workers)

    monkeypatch.setattr(train, "synthetic", no_new_validation)
    stats = tmp_path / "lens_stats.json"
    stats.write_text(json.dumps({"gain": {"p5": 0.5, "p50": 1.0, "p95": 1.5}, "sharpness": {"p5": 0.3, "p50": 1.0, "p95": 3.0},
                                 "noise_0": {"p95": 12.0}, "noise_1": {"p95": 12.0}}))
    again = run(tmp_path / "b", "--steps", "2", "--evaluate-every", "2", "--rate", "0", "--validation", str(stored),
                "--lens-stats", str(stats))
    assert again[0]["s1"] == first[0]["s1"]


def test_a_run_with_consistency_and_ranges_logs_the_consistency(tmp_path):
    log = run(tmp_path, "--steps", "10", "--evaluate-every", "10", "--consistency", "1.0",
              "--ranges", '{"plain_share": 0.4, "bar_width": 50}')
    assert log[0]["consistency"] > 0.0
    assert log[0]["loss"] > log[0]["supervised"]


def test_the_ranges_option_reaches_the_generator(tmp_path, monkeypatch):
    import seamnet.train as train

    seen = []
    real = train.synthetic
    monkeypatch.setattr(train, "synthetic", lambda seeds, data, splits, part, ranges, workers:
                        seen.append(ranges) or real(seeds, data, splits, part, ranges, workers))
    run(tmp_path, "--steps", "2", "--evaluate-every", "2", "--ranges", '{"plain_share": 0.4, "bar_width": 50}')
    assert seen and all(r.plain_share == 0.4 and r.bar_width == 50 for r in seen)


def test_a_run_with_a_teacher_learns_the_labels_of_the_train_part(tmp_path):
    import numpy as np

    from tests.test_dumps import make_dump

    rng = np.random.default_rng(0)
    for clip in ("a", "b", "c"):
        path = make_dump(tmp_path / "data", clip, n=6, belts=1)
        np.save(path / "inputs.npy", rng.integers(0, 255, (6, 2, 544, 64), dtype=np.uint8))
        np.save(path / "masks.npy", np.full((2, 544, 64), 255, np.uint8))
        np.save(path / "belt_masks.npy", np.full((2, 1080, 60), 255, np.uint8))
        np.save(path / "belts.npy", rng.integers(0, 255, (1, 2, 3240, 180), dtype=np.uint8))
    splits = tmp_path / "splits.toml"
    splits.write_text('[occasion.x]\npart = "train"\nclips = ["a.insv"]\n[occasion.y]\npart = "select"\nclips = ["b.insv"]\n'
                      '[occasion.z]\npart = "report"\nclips = ["c.insv"]\n')
    labels = np.zeros((6, 2, 2, 136, 16), np.float32)
    labels[:, 0, 0], labels[:, 1, 0] = -3.0, 3.0  # only the train dump has labels: another part would be an error
    (tmp_path / "labels" / "a").mkdir(parents=True)
    np.save(tmp_path / "labels" / "a" / "teacher.npy", labels)
    out = tmp_path / "out"
    main(["--stage", "synth", "--steps", "40", "--batch", "2", "--out", str(out), "--config", TINY, "--device", "cpu",
          "--synth-pairs", "2", "--validation-pairs", "2", "--workers", "0", "--evaluate-every", "20",
          "--data", str(tmp_path / "data"), "--splits", str(splits), "--teacher", str(tmp_path / "labels"),
          "--teacher-weight", "2.0"])
    log = [json.loads(line) for line in (out / "log.jsonl").read_text().splitlines()]
    assert {"teacher", "supervised"} <= set(log[0])
    assert log[-1]["teacher"] < log[0]["teacher"]
    assert abs(log[0]["loss"] - (log[0]["supervised"] + 2.0 * log[0]["teacher"])) < 1e-4
