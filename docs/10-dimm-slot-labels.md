# 10 · Mapping DF channel indices to DIMM slot labels

**Type:** problem · **Status:** fixed in `79efdbe` (topology, SMBIOS parser and test) and `4214513` (label lookup) · **Area:** topology / dmi / amd-pcm-memory · **Affects:** every backend; labels need root or `CAP_DAC_READ_SEARCH`

## TL;DR
pcm-memory labels channels the way the board does. On AMD, three sources each use a different name for the same channel: the DF event index, the EDAC UMC number and the SMBIOS bank locator ("P0 CHANNEL A"). On the 5965WX, EDAC reports UMCs 0, 3, 5, 6, the DF counts traffic only on indices 0, 3, 5, 6 (so DF index = UMC index), and SMBIOS lists populated slots A, C, E, G. amd-pcm-memory pairs them in sorted order (0→A, 3→C, 5→E, 6→G). This is a heuristic, and `-map=0:A,3:C` overrides it. Writing the parser test also exposed a test bug in how 32 GB DIMM sizes are encoded.

## Symptom
Without labels the output reads "Channel 0, 3, 5, 6". Nothing tells the user that these are the A/C/E/G slots printed on the motherboard. A DIMM that runs hot, or sits on a channel with uneven traffic ([13](13-uneven-channel-traffic.md)), cannot be found that way. The raw sources on the dev host:

```
/sys/devices/system/edac/mc/mc0/rank0:  csrow 0 channel 0  size=16384
/sys/devices/system/edac/mc/mc0/rank3:  csrow 0 channel 3  size=16384
/sys/devices/system/edac/mc/mc0/rank5:  csrow 0 channel 5  size=16384
/sys/devices/system/edac/mc/mc0/rank6:  csrow 0 channel 6  size=16384
   (+ csrow 1 on the same four channels)

$ sudo dmidecode -t 17 | grep -E 'Size|Bank Locator'
  Size: 32 GB              Bank Locator: P0 CHANNEL A
  Size: No Module Installed  Bank Locator: P0 CHANNEL B
  Size: 32 GB              Bank Locator: P0 CHANNEL C
  ...                      (D, F, H empty; E, G 32 GB)
```

`/sys/firmware/dmi/entries/17-*/raw` is mode `0400 root`, so a non-root run sees `Labels : {}`.

Separately, the first version of the `parses_populated_dimm` test built a 32 GB DIMM as size word `0x8000`. Under SMBIOS, bit 15 of that word means "the value is in KB". The parser correctly read it as 0 MB, and the test failed.

## Root cause
No single interface gives "DF counter N = board slot X":

```mermaid
flowchart LR
    DF["amd_df event<br/>0x07 | N<<6<br/>N = 0..7"] -->|"traffic only on<br/>0,3,5,6"| U["UMC index"]
    E["EDAC dimm_location<br/>'csrow c channel Y'"] -->|"Y = 0,3,5,6"| U
    S["SMBIOS type 17<br/>bank locator"] -->|"populated:<br/>A, C, E, G"| L["slot letter"]
    U -.->|"no firmware link;<br/>pair sorted lists"| L
    M["-map=0:A,3:C"] -->|"overrides"| L
```

- The DF and EDAC indices agree: the DF event for an unpopulated index counts zero (see Evidence).
- SMBIOS knows slot letters and sizes but not UMC numbers. The firmware does not publish the UMC-to-letter link. On this board, populated UMCs 0/3/5/6 are not the first four letters, so the letter cannot be computed as `'A' + umc`.
- SMBIOS size word at offset 0x0C: `0x7FFF` means "see the 32-bit extended size at 0x1C", and bit 15 set means KB granularity. 32 768 MB = `0x8000` cannot be stored directly, so firmware writes `0x7FFF` plus the extended field. The real raw entry on this host has `ff 7f` at 0x0C and `00 80 00 00` (32 768) at 0x1C.

## Fix
`src/topology.rs` zips the sorted populated UMCs with the sorted letters of populated slots on the same socket, but only when the counts agree:

```rust
pub fn channel_labels(&self) -> BTreeMap<(usize, usize), String> {
    let mut out = BTreeMap::new();
    for (sock, umcs) in &self.edac_channels {
        let mut letters: Vec<char> = self
            .dimms
            .iter()
            .filter(|d| d.populated() && d.socket() == *sock)
            .filter_map(|d| d.channel_letter())
            .collect();
        letters.sort();
        letters.dedup();
        if letters.len() == umcs.len() {
            for (u, l) in umcs.iter().zip(letters) {
                out.insert((*sock, *u), l.to_string());
            }
        }
    }
    out
}
```

`src/backend/mod.rs` gives the user map priority (`label_for`: "user map > DMI/EDAC heuristic > none"). `src/dmi.rs` decodes the size word:

```rust
let size_mb = match size_raw {
    0 | 0xFFFF => 0,
    0x7FFF if fmt.len() >= 0x20 => {
        u32::from_le_bytes([fmt[0x1C], fmt[0x1D], fmt[0x1E], fmt[0x1F]]) as u64 & 0x7FFF_FFFF
    }
    v if v & 0x8000 != 0 => ((v & 0x7FFF) as u64) / 1024, // KB granularity
    v => v as u64,
};
```

The test now encodes a 32 GB DIMM the way firmware does (`build(0x7FFF, ...)` writes `32768u32` into 0x1C..0x20).

If EDAC is unavailable, the DF backend finds active channels with a 200 ms traffic probe (`probe_active`) and reports that in the backend name. In that case it does not invent labels.

## Evidence
![Traffic per DF channel index: only 0, 3, 5, 6 count](assets/10-df-channel-traffic.svg)

`amd-pcm-memory 1 -i=3 -all -total -json` on the dev host (background load from other processes), total MB/s:

| DF index | sample 1 | sample 2 | sample 3 | mean | EDAC UMC | SMBIOS slot (heuristic) |
|---:|---:|---:|---:|---:|---|---|
| 0 | 7 069 | 4 792 | 2 300 | 4 720 | populated | A, 32 GB |
| 1 | 0 | 0 | 0 | 0 | — | (B empty) |
| 2 | 0 | 0 | 0 | 0 | — | — |
| 3 | 2 392 | 1 590 | 7 710 | 3 897 | populated | C, 32 GB |
| 4 | 0 | 0 | 0 | 0 | — | — |
| 5 | 2 785 | 930 | 1 725 | 1 813 | populated | E, 32 GB |
| 6 | 3 205 | 1 670 | 1 217 | 2 031 | populated | G, 32 GB |
| 7 | 0 | 0 | 0 | 0 | — | — |

Resulting `-topo` line as root: `Labels : {(0, 0): "A", (0, 3): "C", (0, 5): "E", (0, 6): "G"}`. As a normal user: `Labels : {}`.

What is proven and what is assumed:

| claim | basis |
|---|---|
| DF index = UMC index | proven: zero traffic on every index EDAC calls empty |
| UMC set = {0, 3, 5, 6}, slot set = {A, C, E, G} | proven: EDAC and SMBIOS |
| 0→A, 3→C, 5→E, 6→G | **heuristic**: order-preserving pairing, not confirmed by pulling DIMMs |

## How to check it yourself
```bash
# EDAC view (no root)
for f in /sys/devices/system/edac/mc/mc*/rank*; do echo "$f: $(cat $f/dimm_location) size=$(cat $f/size)"; done
# SMBIOS view (root)
sudo dmidecode -t 17 | grep -E 'Size:|Bank Locator'
sudo xxd -s 0x0c -l 2 /sys/firmware/dmi/entries/17-0/raw   # ff7f => extended size
sudo xxd -s 0x1c -l 4 /sys/firmware/dmi/entries/17-0/raw   # 00800000 => 32768 MB
# which DF indices carry traffic
sudo ./target/release/amd-pcm-memory 1 -i=3 -all -total
# resulting labels, and an override
sudo ./target/release/amd-pcm-memory -topo
sudo ./target/release/amd-pcm-memory 1 -i=1 -map=0:A,3:C,5:E,6:G
cargo test --lib dmi
```

## Related
- [`src/topology.rs`](../src/topology.rs) (`channel_labels`, `read_edac`), [`src/dmi.rs`](../src/dmi.rs) (`parse_type17`, tests), [`src/backend/mod.rs`](../src/backend/mod.rs) (`label_for`), [`src/backend/df.rs`](../src/backend/df.rs) (`probe_active`), [`src/cli.rs`](../src/cli.rs) (`-map=`)
- Commits: `79efdbe` (topology, EDAC, SMBIOS), `4214513` (label lookup in backends), `c5ef6fd` (`-map` option)
- [docs/22-zen3-hardware-findings.md](22-zen3-hardware-findings.md) ("Channel map")
- [11 · Zen generation detection](11-zen-generation-detection.md), [13 · Uneven channel traffic](13-uneven-channel-traffic.md)
