//! Bundled assets: fonts (JetBrains Mono, Source Sans 3, CMU Serif Bold),
//! the LearnHarness mark SVG (`learnharness/components/lh-mark.tsx`),
//! Zapf-Dingbats ✓/✗ glyph marks (`learnharness/components/ui/glyph-mark.tsx`),
//! and the full Lucide icon catalog from `gpui_kit::assets::AllAssets`.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

/// Bundled `LhMark` spiral layer (TS `learnharness/components/lh-mark.tsx`).
pub const LH_MARK_SPIRAL_PATH: &str = "icons/lh-mark-spiral.svg";
/// Bundled `LhMark` ring + dot layer (TS `learnharness/components/lh-mark.tsx`).
pub const LH_MARK_RING_PATH: &str = "icons/lh-mark-ring.svg";
/// Bundled Zapf-Dingbats checkmark (TS `learnharness/components/ui/glyph-mark.tsx`).
pub const GLYPH_CHECK_PATH: &str = "icons/glyph-check.svg";
/// Bundled Zapf-Dingbats ballot X (TS `learnharness/components/ui/glyph-mark.tsx`).
pub const GLYPH_X_PATH: &str = "icons/glyph-x.svg";

const LH_MARK_SPIRAL_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 806 806" fill-rule="evenodd" clip-rule="evenodd" stroke-linejoin="round" stroke-miterlimit="2">
<g transform="matrix(1,0,0,1,-109.002299,-109.002299)">
<g transform="matrix(0.939904,0,0,0.939904,30.769428,30.766742)">
<g transform="matrix(-0.232199,0,0,0.232199,1384.403797,-416.791824)">
<g transform="matrix(0.573992,-2.142166,2.142166,0.573992,-5516.07298,4432.117471)">
<path fill="currentColor" d="M1234.728,3305.937C871.642,3324.965 587,3624.915 587,3988.5C587,4365.734 893.266,4672 1270.5,4672C1647.734,4672 1954,4365.734 1954,3988.5C1954,3880.637 1928.472,3774.304 1879.503,3678.197L1794.243,3721.64C1836.356,3804.292 1858.31,3895.737 1858.31,3988.5C1858.31,4312.921 1594.921,4576.31 1270.5,4576.31C946.079,4576.31 682.69,4312.921 682.69,3988.5C682.69,3675.817 927.482,3417.86 1239.736,3401.496L1234.728,3305.937Z"/>
</g></g></g></g></svg>"#;

const LH_MARK_RING_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 806 806" fill-rule="evenodd" clip-rule="evenodd" stroke-linejoin="round" stroke-miterlimit="2">
<g transform="matrix(1,0,0,1,-109.002299,-109.002299)">
<g transform="matrix(0.939904,0,0,0.939904,30.769428,30.766742)">
<g transform="matrix(-0.232199,0,0,0.232199,1384.403797,-416.791824)">
<g transform="matrix(1.261034,0,0,1.261034,1170.373407,-2014.261188)">
<path fill="currentColor" d="M1270.5,3305C893.266,3305 587,3611.266 587,3988.5C587,4365.734 893.266,4672 1270.5,4672C1647.734,4672 1954,4365.734 1954,3988.5C1954,3611.266 1647.734,3305 1270.5,3305ZM1270.5,3471.537C1555.819,3471.537 1787.463,3703.181 1787.463,3988.5C1787.463,4273.819 1555.819,4505.463 1270.5,4505.463C985.181,4505.463 753.537,4273.819 753.537,3988.5C753.537,3703.181 985.181,3471.537 1270.5,3471.537Z"/>
</g>
<g transform="matrix(1.261034,0,0,1.261034,3139.627182,-45.007413)">
<circle cx="1270.5" cy="3988.5" r="683.5" fill="currentColor"/>
</g></g></g></g></svg>"#;

const GLYPH_CHECK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="78 -1444 1392 1464" fill="currentColor">
<path d="M1470 1409Q1211 1120 984.5 811.0Q758 502 568 177Q554 153 533 110Q468 -20 348 -20Q297 -20 264.0 -5.0Q231 10 203 47Q180 79 160.0 130.5Q140 182 113 282Q111 288 109 297Q78 408 78 436Q78 493 144.5 540.5Q211 588 276 588Q297 588 310.0 575.5Q323 563 340 522Q350 497 365 454Q399 358 422 358Q442 358 580 577Q712 786 807 928Q940 1127 1009.5 1215.5Q1079 1304 1135 1350Q1184 1390 1261.0 1413.0Q1338 1436 1456 1444Z" transform="scale(1,-1)"/>
</svg>"#;

const GLYPH_X_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 -1346 1169 1491" fill="currentColor">
<path d="M1169 1266Q1065 1134 964.5 1004.0Q864 874 766 743Q818 637 872.0 521.5Q926 406 983 276L954 252L956 231Q947 222 936.5 214.5Q926 207 913 201L924 168Q913 148 896.0 135.5Q879 123 859 119Q838 120 769.5 217.5Q701 315 588 504Q481 357 380.5 201.0Q280 45 186 -121Q162 -133 136.0 -139.0Q110 -145 82 -145H70Q41 -118 23.5 -87.5Q6 -57 6 -39Q6 -29 9.0 -15.0Q12 -1 18 20L0 53Q36 144 152.5 309.5Q269 475 469 723Q429 829 388.5 944.0Q348 1059 299 1206Q312 1234 327.0 1251.0Q342 1268 354 1268Q362 1268 370.0 1263.5Q378 1259 387 1249Q393 1255 401.0 1258.5Q409 1262 418 1262H426Q433 1272 441.0 1279.0Q449 1286 459 1292H461Q490 1292 571 1120Q620 1016 653 950Q712 1018 805 1129Q983 1341 1001 1341Q1012 1341 1029.5 1331.5Q1047 1322 1071 1303L1116 1346Q1132 1329 1145.5 1309.0Q1159 1289 1169 1266Z" transform="scale(1,-1)"/>
</svg>"#;

/// Composite asset source serving LearnHarness custom SVGs plus the full Lucide icon set.
pub struct LhAssets;

impl AssetSource for LhAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            LH_MARK_SPIRAL_PATH => Ok(Some(Cow::Borrowed(LH_MARK_SPIRAL_SVG))),
            LH_MARK_RING_PATH => Ok(Some(Cow::Borrowed(LH_MARK_RING_SVG))),
            GLYPH_CHECK_PATH => Ok(Some(Cow::Borrowed(GLYPH_CHECK_SVG))),
            GLYPH_X_PATH => Ok(Some(Cow::Borrowed(GLYPH_X_SVG))),
            _ => gpui_kit::assets::AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::AllAssets.list(path)
    }
}

/// Register bundled JetBrains Mono, Source Sans 3, and CMU Serif Bold TTFs with GPUI.
/// Must be called before opening the first window so no fallback fonts flash.
pub fn register_bundled_fonts(cx: &mut gpui_kit::App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/SourceSans3-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/SourceSans3-It.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/SourceSans3-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/SourceSans3-Semibold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/SourceSans3-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/SourceSans3-Black.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/cmunbx.ttf")),
    ];
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        tracing::warn!(error = %err, "failed to register bundled LearnHarness fonts");
    }
}
