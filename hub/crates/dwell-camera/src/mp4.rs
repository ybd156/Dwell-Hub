//! 极简 fMP4（ISO BMFF 分片）封装器：把 H.264 访问单元封装成 MSE 可直接 `appendBuffer` 的
//! `ftyp+moov` 初始化段与 `moof+mdat` 媒体分片（每个分片从关键帧开始，便于随时加入）。

use crate::h264::{
    annexb_to_avcc, avcc_config, codec_string, nal_type, parse_sps, split_annexb, AccessUnit, SpsInfo,
};

/// 封装输出：初始化段或媒体分片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuxOut {
    Init {
        codec: String,
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    Fragment {
        data: Vec<u8>,
        keyframe: bool,
    },
}

const TIMESCALE: u32 = 90_000;
const DEFAULT_DURATION: u32 = 3_600; // 40ms

struct Sample {
    data: Vec<u8>,
    start: u64, // 90kHz ticks
    keyframe: bool,
}

pub struct Fmp4Muxer {
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    info: Option<SpsInfo>,
    codec: Option<String>,
    seq: u32,
    emitted_init: bool,
    pending: Vec<Sample>,
}

impl Default for Fmp4Muxer {
    fn default() -> Self {
        Self::new()
    }
}

impl Fmp4Muxer {
    pub fn new() -> Self {
        Self {
            sps: None,
            pps: None,
            info: None,
            codec: None,
            seq: 0,
            emitted_init: false,
            pending: Vec::new(),
        }
    }

    pub fn codec(&self) -> Option<&str> {
        self.codec.as_deref()
    }

    /// 送入一个访问单元，返回需要广播的初始化段 / 分片。
    pub fn push(&mut self, au: &AccessUnit) -> Vec<MuxOut> {
        let mut out = Vec::new();
        // 1. 提取 SPS / PPS（若访问单元带内携带）
        let mut new_sps: Option<Vec<u8>> = None;
        let mut new_pps: Option<Vec<u8>> = None;
        for nal in split_annexb(&au.data) {
            match nal_type(nal) {
                7 => new_sps = Some(nal.to_vec()),
                8 => new_pps = Some(nal.to_vec()),
                _ => {}
            }
        }
        let mut changed = false;
        if let Some(s) = new_sps {
            if self.sps.as_deref() != Some(s.as_slice()) {
                self.sps = Some(s);
                changed = true;
            }
        }
        if let Some(p) = new_pps {
            if self.pps.as_deref() != Some(p.as_slice()) {
                self.pps = Some(p);
                changed = true;
            }
        }
        if changed || self.info.is_none() {
            if let (Some(sps), Some(pps)) = (self.sps.as_ref(), self.pps.as_ref()) {
                if let Some(info) = parse_sps(sps) {
                    let codec = codec_string(&info);
                    if changed || self.codec.is_none() {
                        self.info = Some(info);
                        self.codec = Some(codec.clone());
                        let data = build_init(&info, &avcc_config(sps, pps));
                        self.emitted_init = true;
                        out.push(MuxOut::Init {
                            codec,
                            width: info.width,
                            height: info.height,
                            data,
                        });
                    }
                }
            }
        }

        // 2. 时间线
        let ticks = au.pts_ms.saturating_mul(TIMESCALE as u64 / 1000);
        let avcc = annexb_to_avcc(&au.data);
        if avcc.is_empty() {
            return out;
        }
        if au.keyframe {
            if !self.pending.is_empty() {
                let last_start = self.pending.last().map(|s| s.start).unwrap_or(0);
                let tail = ticks.saturating_sub(last_start);
                if let Some(frag) = self.flush_fragment(tail) {
                    out.push(frag);
                }
            }
            self.pending.push(Sample {
                data: avcc,
                start: ticks,
                keyframe: true,
            });
        } else if !self.pending.is_empty() {
            self.pending.push(Sample {
                data: avcc,
                start: ticks,
                keyframe: false,
            });
        }
        // 还没等到关键帧的帧直接丢弃（新订阅者从关键帧开始才可解码）
        out
    }

    /// 结束当前分片：把已缓存的样本立即封成一个 `moof+mdat`（录像分段收尾时用）。
    pub fn finish(&mut self) -> Option<MuxOut> {
        self.flush_fragment(DEFAULT_DURATION as u64)
    }

    fn flush_fragment(&mut self, tail_ticks: u64) -> Option<MuxOut> {
        let samples = std::mem::take(&mut self.pending);
        if samples.is_empty() || !self.emitted_init || self.info.is_none() {
            return None;
        }
        let mut entries: Vec<(Vec<u8>, u32, bool)> = Vec::with_capacity(samples.len());
        for i in 0..samples.len() {
            let dur = if i + 1 < samples.len() {
                samples[i + 1].start.saturating_sub(samples[i].start)
            } else {
                tail_ticks
            };
            let dur = clamp_duration(dur);
            entries.push((samples[i].data.clone(), dur, samples[i].keyframe));
        }
        let base = samples[0].start;
        let data = self.build_fragment(&entries, base);
        Some(MuxOut::Fragment {
            data,
            keyframe: true,
        })
    }

    fn build_fragment(&mut self, samples: &[(Vec<u8>, u32, bool)], base_ticks: u64) -> Vec<u8> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let mfhd = full_box(*b"mfhd", 0, 0, &seq.to_be_bytes());
        let tfhd = full_box(*b"tfhd", 0, 0x020000, &1u32.to_be_bytes());
        let tfdt = full_box(*b"tfdt", 1, 0, &base_ticks.to_be_bytes());

        let flags: u32 = 0x000001 | 0x000100 | 0x000200 | 0x000400; // data-offset | duration | size | flags
        let trun_len = 8 + 4 + 4 + 4 + samples.len() * 12;
        let moof_size = 8 + mfhd.len() + 8 + tfhd.len() + tfdt.len() + trun_len;
        let data_offset = (moof_size + 8) as u32;

        let mut tp = Vec::with_capacity(12 + samples.len() * 12);
        tp.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        tp.extend_from_slice(&data_offset.to_be_bytes());
        for (data, dur, key) in samples {
            tp.extend_from_slice(&dur.to_be_bytes());
            tp.extend_from_slice(&(data.len() as u32).to_be_bytes());
            // sample_flags: 关键帧 depends_on=2(0x02000000)；非关键帧 depends_on=1 + non_sync(0x00010000)
            let sf: u32 = if *key { 0x0200_0000 } else { 0x0101_0000 };
            tp.extend_from_slice(&sf.to_be_bytes());
        }
        let trun = full_box(*b"trun", 0, flags, &tp);
        let traf = boxed(*b"traf", &[tfhd, tfdt, trun].concat());
        let moof = boxed(*b"moof", &[mfhd, traf].concat());
        debug_assert_eq!(moof.len(), moof_size);
        let mdat_payload: Vec<u8> = samples.iter().flat_map(|(d, _, _)| d.iter().copied()).collect();
        let mdat = boxed(*b"mdat", &mdat_payload);
        [moof, mdat].concat()
    }
}

fn clamp_duration(d: u64) -> u32 {
    if d == 0 || d > TIMESCALE as u64 * 2 {
        DEFAULT_DURATION
    } else {
        d as u32
    }
}

fn boxed(typ: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + payload.len());
    v.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    v.extend_from_slice(&typ);
    v.extend_from_slice(payload);
    v
}

fn full_box(typ: [u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(4 + payload.len());
    p.extend_from_slice(&(((version as u32) << 24) | (flags & 0x00ff_ffff)).to_be_bytes());
    p.extend_from_slice(payload);
    boxed(typ, &p)
}

fn unity_matrix() -> Vec<u8> {
    let m: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
    m.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn build_init(info: &SpsInfo, avcc: &[u8]) -> Vec<u8> {
    let w = info.width as u16;
    let h = info.height as u16;

    // ftyp
    let mut ftyp_p = Vec::new();
    ftyp_p.extend_from_slice(b"isom");
    ftyp_p.extend_from_slice(&0x200u32.to_be_bytes());
    for brand in [b"isom", b"iso5", b"avc1", b"mp41"] {
        ftyp_p.extend_from_slice(brand);
    }
    let ftyp = boxed(*b"ftyp", &ftyp_p);

    // mvhd
    let mut mvhd_p = Vec::new();
    mvhd_p.extend_from_slice(&0u32.to_be_bytes()); // creation
    mvhd_p.extend_from_slice(&0u32.to_be_bytes()); // modification
    mvhd_p.extend_from_slice(&1000u32.to_be_bytes()); // timescale
    mvhd_p.extend_from_slice(&0u32.to_be_bytes()); // duration
    mvhd_p.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate
    mvhd_p.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
    mvhd_p.extend_from_slice(&[0u8; 2]);
    mvhd_p.extend_from_slice(&[0u8; 8]);
    mvhd_p.extend_from_slice(&unity_matrix());
    mvhd_p.extend_from_slice(&[0u8; 24]); // pre_defined
    mvhd_p.extend_from_slice(&2u32.to_be_bytes()); // next_track_ID
    let mvhd = full_box(*b"mvhd", 0, 0, &mvhd_p);

    // tkhd
    let mut tkhd_p = Vec::new();
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // creation
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // modification
    tkhd_p.extend_from_slice(&1u32.to_be_bytes()); // track_ID
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // reserved
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // duration
    tkhd_p.extend_from_slice(&[0u8; 8]); // reserved
    tkhd_p.extend_from_slice(&0u16.to_be_bytes()); // layer
    tkhd_p.extend_from_slice(&0u16.to_be_bytes()); // alternate_group
    tkhd_p.extend_from_slice(&0u16.to_be_bytes()); // volume
    tkhd_p.extend_from_slice(&0u16.to_be_bytes()); // reserved
    tkhd_p.extend_from_slice(&unity_matrix());
    tkhd_p.extend_from_slice(&((w as u32) << 16).to_be_bytes());
    tkhd_p.extend_from_slice(&((h as u32) << 16).to_be_bytes());
    let tkhd = full_box(*b"tkhd", 0, 0x000003, &tkhd_p);

    // mdhd
    let mut mdhd_p = Vec::new();
    mdhd_p.extend_from_slice(&0u32.to_be_bytes());
    mdhd_p.extend_from_slice(&0u32.to_be_bytes());
    mdhd_p.extend_from_slice(&TIMESCALE.to_be_bytes());
    mdhd_p.extend_from_slice(&0u32.to_be_bytes());
    mdhd_p.extend_from_slice(&0x55C4u16.to_be_bytes()); // und
    mdhd_p.extend_from_slice(&0u16.to_be_bytes());
    let mdhd = full_box(*b"mdhd", 0, 0, &mdhd_p);

    // hdlr
    let mut hdlr_p = Vec::new();
    hdlr_p.extend_from_slice(&0u32.to_be_bytes()); // pre_defined
    hdlr_p.extend_from_slice(b"vide");
    hdlr_p.extend_from_slice(&[0u8; 12]);
    hdlr_p.extend_from_slice(b"VideoHandler\0");
    let hdlr = full_box(*b"hdlr", 0, 0, &hdlr_p);

    // vmhd
    let mut vmhd_p = Vec::new();
    vmhd_p.extend_from_slice(&0u16.to_be_bytes());
    vmhd_p.extend_from_slice(&[0u8; 6]);
    let vmhd = full_box(*b"vmhd", 0, 1, &vmhd_p);

    // dinf
    let url = full_box(*b"url ", 0, 1, &[]);
    let mut dref_p = Vec::new();
    dref_p.extend_from_slice(&1u32.to_be_bytes());
    dref_p.extend_from_slice(&url);
    let dref = full_box(*b"dref", 0, 0, &dref_p);
    let dinf = boxed(*b"dinf", &dref);

    // stsd → avc1 → avcC
    let mut avc1_p = Vec::new();
    avc1_p.extend_from_slice(&[0u8; 6]); // reserved
    avc1_p.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    avc1_p.extend_from_slice(&[0u8; 16]); // pre_defined / reserved / pre_defined[3]
    avc1_p.extend_from_slice(&w.to_be_bytes());
    avc1_p.extend_from_slice(&h.to_be_bytes());
    avc1_p.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horizresolution 72dpi
    avc1_p.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vertresolution
    avc1_p.extend_from_slice(&0u32.to_be_bytes()); // reserved
    avc1_p.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    avc1_p.extend_from_slice(&[0u8; 32]); // compressorname
    avc1_p.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
    avc1_p.extend_from_slice(&0xFFFFu16.to_be_bytes()); // pre_defined = -1
    avc1_p.extend_from_slice(&boxed(*b"avcC", avcc));
    let avc1 = boxed(*b"avc1", &avc1_p);

    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&avc1);
    let stsd = full_box(*b"stsd", 0, 0, &stsd_p);

    let stts = full_box(*b"stts", 0, 0, &0u32.to_be_bytes());
    let stsc = full_box(*b"stsc", 0, 0, &0u32.to_be_bytes());
    let mut stsz_p = Vec::new();
    stsz_p.extend_from_slice(&0u32.to_be_bytes());
    stsz_p.extend_from_slice(&0u32.to_be_bytes());
    let stsz = full_box(*b"stsz", 0, 0, &stsz_p);
    let stco = full_box(*b"stco", 0, 0, &0u32.to_be_bytes());
    let stbl = boxed(*b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
    let minf = boxed(*b"minf", &[vmhd, dinf, stbl].concat());
    let mdia = boxed(*b"mdia", &[mdhd, hdlr, minf].concat());
    let trak = boxed(*b"trak", &[tkhd, mdia].concat());

    // mvex → trex
    let mut trex_p = Vec::new();
    trex_p.extend_from_slice(&1u32.to_be_bytes());
    trex_p.extend_from_slice(&1u32.to_be_bytes());
    trex_p.extend_from_slice(&0u32.to_be_bytes());
    trex_p.extend_from_slice(&0u32.to_be_bytes());
    trex_p.extend_from_slice(&0u32.to_be_bytes());
    let trex = full_box(*b"trex", 0, 0, &trex_p);
    let mvex = boxed(*b"mvex", &trex);

    let moov = boxed(*b"moov", &[mvhd, trak, mvex].concat());
    [ftyp, moov].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &[u8] = &[
        0x67, 0x42, 0xC0, 0x1F, 0xDA, 0x01, 0x40, 0x16, 0xE8, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40,
        0x00, 0x00, 0x0C, 0x83, 0xC6, 0x0C, 0xA8,
    ];
    const PPS: &[u8] = &[0x68, 0xCE, 0x3C, 0x80];

    fn au(key: bool, pts_ms: u64) -> AccessUnit {
        let mut data = Vec::new();
        if key {
            for nal in [SPS, PPS] {
                data.extend_from_slice(&[0, 0, 0, 1]);
                data.extend_from_slice(nal);
            }
            data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]);
        } else {
            data.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9A, 0x01, 0x02]);
        }
        AccessUnit { data, pts_ms, keyframe: key }
    }

    fn boxes(data: &[u8]) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 8 <= data.len() {
            let size = u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize;
            let typ = String::from_utf8_lossy(&data[i + 4..i + 8]).to_string();
            out.push((typ, size));
            if size < 8 { break; }
            i += size;
        }
        out
    }

    #[test]
    fn emits_init_then_fragment_at_next_keyframe() {
        let mut m = Fmp4Muxer::new();
        // 首帧非关键帧被丢弃
        assert!(m.push(&au(false, 0)).is_empty());
        let out = m.push(&au(true, 40));
        assert_eq!(out.len(), 1);
        match &out[0] {
            MuxOut::Init { codec, width, height, data } => {
                assert_eq!(codec, "avc1.42C01F");
                assert_eq!((*width, *height), (1280, 720));
                let b = boxes(data);
                assert_eq!(b[0].0, "ftyp");
                assert_eq!(b[1].0, "moov");
                assert_eq!(b[0].1 + b[1].1, data.len());
            }
            other => panic!("expected init, got {other:?}"),
        }
        assert!(m.push(&au(false, 80)).is_empty());
        assert!(m.push(&au(false, 120)).is_empty());
        // 下一个关键帧到来 → 上一个 GOP 成片
        let out = m.push(&au(true, 160));
        assert_eq!(out.len(), 1);
        match &out[0] {
            MuxOut::Fragment { data, keyframe } => {
                assert!(*keyframe);
                let b = boxes(data);
                assert_eq!(b[0].0, "moof");
                assert_eq!(b[1].0, "mdat");
                assert_eq!(b[0].1 + b[1].1, data.len());
                // trun data_offset 指向 mdat 负载起点
                let moof_size = b[0].1;
                let needle = (moof_size as u32 + 8).to_be_bytes();
                assert!(data[..moof_size].windows(4).any(|w| w == needle), "data_offset 应为 moof 长度 + 8");
                // moof = 8 + mfhd(16) + 8 + traf(8 + tfhd(16) + tfdt(20) + trun(8+12+36)) = 124
                assert_eq!(moof_size, 124);
                // mdat 负载 = 3 个 AVCC 样本：关键帧 42 字节（SPS 22 + PPS 4 + IDR 4，各加 4 字节长度）+ 两个 8 字节非关键帧
                let mdat_payload = &data[moof_size + 8..];
                assert_eq!(mdat_payload.len(), 42 + 8 + 8);
            }
            other => panic!("expected fragment, got {other:?}"),
        }
    }

    #[test]
    fn durations_reflect_pts_deltas() {
        let mut m = Fmp4Muxer::new();
        m.push(&au(true, 0));
        m.push(&au(false, 40));
        m.push(&au(false, 80));
        let out = m.push(&au(true, 120));
        let MuxOut::Fragment { data, .. } = &out[0] else { panic!() };
        // trun 负载位于 moof 末尾：最后 36 字节是 3 个样本条目
        let moof_size = 124;
        let entries = &data[moof_size - 36..moof_size];
        let d0 = u32::from_be_bytes(entries[0..4].try_into().unwrap());
        let d1 = u32::from_be_bytes(entries[12..16].try_into().unwrap());
        let d2 = u32::from_be_bytes(entries[24..28].try_into().unwrap());
        assert_eq!((d0, d1, d2), (3600, 3600, 3600));
    }

    #[test]
    fn finish_flushes_pending_tail_once() {
        let mut m = Fmp4Muxer::new();
        assert!(matches!(m.push(&au(true, 40))[0], MuxOut::Init { .. }));
        // 下一个关键帧到来时，前一个关键帧起的分片被刷出
        let out = m.push(&au(true, 80));
        assert!(matches!(out[0], MuxOut::Fragment { keyframe: true, .. }));
        // 尾部的非关键帧先留在 pending，finish 时按默认时长补齐并刷出
        assert!(m.push(&au(false, 120)).is_empty());
        let tail = m.finish().expect("尾帧应被刷出");
        match tail {
            MuxOut::Fragment { data, keyframe } => {
                // 尾部分片从上一个关键帧开始，所以 keyframe 仍为 true
                assert!(keyframe);
                let types: Vec<String> = boxes(&data).into_iter().map(|(t, _)| t).collect();
                assert!(types.contains(&"moof".to_string()));
                assert!(types.contains(&"mdat".to_string()));
            }
            other => panic!("期望分片，得到 {other:?}"),
        }
        assert!(m.finish().is_none(), "没有待刷样本时不应重复输出");
    }
}
