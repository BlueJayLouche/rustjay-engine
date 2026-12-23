# The learned activation's weights

`beat.bin` holds the weights `src/model.rs` runs. `golden.bin` holds 400 frames of the model's input with PyTorch's output on them, for the parity test.

[rustjay-audio-model](https://github.com/BlueJayLouche/rustjay-audio-model)'s `export.py` (commit 8129d12) wrote both from run r4, which `train.py` trained at commit 2788da2. That is 135,158 weights, with BatchNorm folded in. The repo's README has the model's scores.

The model was trained on two sources:

- **Slakh2100:** E. Manilow, G. Wichern, P. Seetharaman and J. Le Roux, "Cutting Music Source Separation Some Slakh: A Dataset to Study the Impact of Training Data Quality and Quantity", WASPAA 2019. <https://zenodo.org/records/4599666>, CC BY 4.0.
- **180 renders of rustjay-audio-model's own songs**, made with outline and transit. Their drums are Bitwig Studio's factory one-shots, from its Drum Machines and Classic Drum Machines packages.

`golden.bin`'s input comes from an eval render. Its drums are CC0: spaghettiSFX's Basic Drum Sample Pack 01, on Freesound.
