//! The cutting machines Umber knows, and what differs between them.
//!
//! A job is planned against one row of [`Machine::ALL`]: how far the machine
//! reaches, which mats it takes, how it is told the force and the speed. The
//! first release that could reach a cutter looked for one product id, and an
//! artist's Portrait 4 was listed as found and then reported as not found. A
//! list of ids was the wrong shape for the question, because every difference
//! between two machines is one more thing a job has to get right, and a table
//! is where a difference is written once.
//!
//! **Nobody working on Umber has cut with any of these but as reported by one
//! artist's Portrait 4**, and [`Machine::tried`] says which rows that covers.
//! The facts are inkscape-silhouette's `Graphtec.py` (fablabnbg,
//! GPL-2.0-or-later), reimplemented: the ids, the widths, the mat numbers and
//! which machines take which form of each command. Where that file marks a
//! figure as a guess, the row here says so too.
//!
//! No platform is in this module. Which device is plugged in is
//! `umber-app::cutter`'s to find out; what a machine *is* can be tested with
//! no USB port.

/// Silhouette's USB vendor id, and Graphtec's, who make them.
pub const VENDOR: u16 = 0x0b4d;
/// The vendor id the Cameo 5 Alpha and Alpha Plus answer to.
pub const VENDOR_ALPHA: u16 = 0x3844;

/// How a machine is spoken to. The three differ in which commands set the
/// force, the speed and the tool, and in whether a mat is declared at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// The Cameo 4 and everything since, both later Portraits included.
    /// Every setting names its tool holder, and the mat is declared.
    Cameo4,
    /// The Cameo 3 alone: the Cameo 4's commands in an older order.
    Cameo3,
    /// Everything before it: settings with no tool holder, a media command,
    /// and no mat command.
    Older,
}

/// A cutting mat, by the number the machine knows it as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mat {
    /// 12 by 12 inches.
    Cameo12x12,
    /// 12 across by 24 long.
    Cameo12x24,
    /// 8 across by 12 long.
    Portrait8x12,
    /// 15 by 15 inches.
    CameoPlus15x15,
    /// 24 by 24 inches.
    CameoPro24x24,
    /// 8.5 across by 12 long, the Portrait 4's.
    Portrait8_5x12,
}

impl Mat {
    pub const ALL: [Mat; 6] = [
        Mat::Cameo12x12,
        Mat::Cameo12x24,
        Mat::Portrait8x12,
        Mat::CameoPlus15x15,
        Mat::CameoPro24x24,
        Mat::Portrait8_5x12,
    ];

    /// The number after `TG`.
    pub fn code(self) -> u8 {
        match self {
            Mat::Cameo12x12 => 1,
            Mat::Cameo12x24 => 2,
            Mat::Portrait8x12 => 3,
            Mat::CameoPlus15x15 => 8,
            Mat::CameoPro24x24 => 9,
            Mat::Portrait8_5x12 => 11,
        }
    }

    /// Across and along, in inches.
    pub fn inches(self) -> (f32, f32) {
        match self {
            Mat::Cameo12x12 => (12.0, 12.0),
            Mat::Cameo12x24 => (12.0, 24.0),
            Mat::Portrait8x12 => (8.0, 12.0),
            Mat::CameoPlus15x15 => (15.0, 15.0),
            Mat::CameoPro24x24 => (24.0, 24.0),
            Mat::Portrait8_5x12 => (8.5, 12.0),
        }
    }

    /// How it is said: "8.5 by 12 inch".
    pub fn label(self) -> &'static str {
        match self {
            Mat::Cameo12x12 => "12 by 12 inch",
            Mat::Cameo12x24 => "12 by 24 inch",
            Mat::Portrait8x12 => "8 by 12 inch",
            Mat::CameoPlus15x15 => "15 by 15 inch",
            Mat::CameoPro24x24 => "24 by 24 inch",
            Mat::Portrait8_5x12 => "8.5 by 12 inch",
        }
    }

    /// Whether a page of this size in millimetres lies on the mat. A tenth of
    /// a millimetre of slack, because Letter is 215.9 and the mat it is made
    /// for is 215.9 by a different rounding.
    pub fn holds(self, page_mm: (f32, f32)) -> bool {
        let (across, along) = self.inches();
        page_mm.0 <= across * 25.4 + 0.1 && page_mm.1 <= along * 25.4 + 0.1
    }
}

/// One model of cutter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Machine {
    pub vendor: u16,
    pub product: u16,
    /// The name it is sold under.
    pub name: &'static str,
    pub family: Family,
    /// How far across it cuts, in millimetres.
    pub width_mm: f32,
    /// The longest media it is told about.
    pub length_mm: f32,
    /// The mats it takes, smallest first. Empty where the machine is never
    /// told about a mat, which is every [`Family::Older`] one.
    pub mats: &'static [Mat],
    /// Tool holders: one, or two. A machine with two is told which to use.
    pub holders: u8,
    /// The most force it accepts.
    pub max_pressure: u8,
    /// The fastest it is told to go.
    pub max_speed: u8,
    /// Whether it reads registration marks.
    pub marks: bool,
    /// Whether an AutoBlade's depth can be set from here.
    pub autoblade: bool,
    /// Whether anybody has reported cutting with it from Umber.
    pub tried: bool,
}

const fn row(
    vendor: u16,
    product: u16,
    name: &'static str,
    family: Family,
    width_mm: f32,
    length_mm: f32,
    mats: &'static [Mat],
) -> Machine {
    let (holders, max_speed, autoblade) = match family {
        Family::Cameo4 => (2, 30, true),
        Family::Cameo3 => (2, 10, true),
        Family::Older => (1, 10, false),
    };
    Machine {
        vendor,
        product,
        name,
        family,
        width_mm,
        length_mm,
        mats,
        holders,
        max_pressure: 33,
        max_speed,
        marks: true,
        autoblade,
        tried: false,
    }
}

const PORTRAIT_MAT: &[Mat] = &[Mat::Portrait8x12];
const PORTRAIT_4_MAT: &[Mat] = &[Mat::Portrait8_5x12];
const CAMEO_MATS: &[Mat] = &[Mat::Cameo12x12, Mat::Cameo12x24];
const PLUS_MATS: &[Mat] = &[Mat::Cameo12x12, Mat::Cameo12x24, Mat::CameoPlus15x15];
const PRO_MATS: &[Mat] = &[
    Mat::Cameo12x12,
    Mat::Cameo12x24,
    Mat::CameoPlus15x15,
    Mat::CameoPro24x24,
];

impl Machine {
    /// Every machine Umber knows.
    ///
    /// **Which mats go with which machine is Umber's reading**, from the mat
    /// each is sold with and the ones as narrow as its bed: the reference
    /// lets the person choose any mat for any machine and has no such table.
    pub const ALL: [Machine; 19] = [
        Machine {
            holders: 1,
            ..row(
                VENDOR,
                0x113a,
                "Portrait 3",
                Family::Cameo4,
                203.0,
                18290.0,
                PORTRAIT_MAT,
            )
        },
        Machine {
            holders: 1,
            // An artist's Portrait 4 is the one machine Umber has been
            // pointed at. With 0.1.11 it found the marks and cut, too far
            // to the right, under the Portrait 3's mat. This stays false
            // until a cut is reported landing where it was drawn.
            ..row(
                VENDOR,
                0x113f,
                "Portrait 4",
                Family::Cameo4,
                216.0,
                18290.0,
                PORTRAIT_4_MAT,
            )
        },
        row(
            VENDOR,
            0x1137,
            "Cameo 4",
            Family::Cameo4,
            304.8,
            3000.0,
            CAMEO_MATS,
        ),
        // The reference calls this width a bit of a guess.
        row(
            VENDOR,
            0x1138,
            "Cameo 4 Plus",
            Family::Cameo4,
            372.0,
            3000.0,
            PLUS_MATS,
        ),
        row(
            VENDOR,
            0x1139,
            "Cameo 4 Pro",
            Family::Cameo4,
            600.0,
            3000.0,
            PRO_MATS,
        ),
        row(
            VENDOR,
            0x1140,
            "Cameo 5",
            Family::Cameo4,
            330.2,
            3000.0,
            CAMEO_MATS,
        ),
        row(
            VENDOR,
            0x1141,
            "Cameo 5 Plus",
            Family::Cameo4,
            372.0,
            3000.0,
            PLUS_MATS,
        ),
        row(
            VENDOR,
            0x1146,
            "Cameo Pro Mk II",
            Family::Cameo4,
            609.0,
            18290.0,
            PRO_MATS,
        ),
        Machine {
            // The reference lets an Alpha's first pressure command reach 40
            // and then sends a second that stops at 33, so 33 is what it
            // leaves the machine at, and what Umber sends.
            max_pressure: 33,
            ..row(
                VENDOR_ALPHA,
                0x0001,
                "Cameo 5 Alpha",
                Family::Cameo4,
                330.2,
                3000.0,
                CAMEO_MATS,
            )
        },
        Machine {
            // The reference lets an Alpha's first pressure command reach 40
            // and then sends a second that stops at 33, so 33 is what it
            // leaves the machine at, and what Umber sends.
            max_pressure: 33,
            ..row(
                VENDOR_ALPHA,
                0x0002,
                "Cameo 5 Alpha Plus",
                Family::Cameo4,
                372.0,
                3000.0,
                PLUS_MATS,
            )
        },
        row(
            VENDOR,
            0x112f,
            "Cameo 3",
            Family::Cameo3,
            304.8,
            3000.0,
            CAMEO_MATS,
        ),
        row(VENDOR, 0x112b, "Cameo 2", Family::Older, 304.0, 3000.0, &[]),
        // The reference adds a 9 mm left margin for this one when it cuts
        // without marks, as a physical limit. Umber does not: untried.
        row(VENDOR, 0x1121, "Cameo", Family::Older, 304.0, 3000.0, &[]),
        Machine {
            // The one older machine whose AutoBlade the reference sets.
            autoblade: true,
            ..row(
                VENDOR,
                0x1132,
                "Portrait 2",
                Family::Older,
                203.0,
                3000.0,
                &[],
            )
        },
        row(
            VENDOR,
            0x1123,
            "Portrait",
            Family::Older,
            206.0,
            3000.0,
            &[],
        ),
        row(
            VENDOR,
            0x110a,
            "Craft Robo CC200-20",
            Family::Older,
            200.0,
            1000.0,
            &[],
        ),
        // The reference gives the three below no width and no word on
        // registration marks. 200 mm is the narrowest any machine here has,
        // so it is the reading that cannot send a blade off the bed.
        Machine {
            marks: false,
            ..row(
                VENDOR,
                0x111a,
                "Craft Robo CC300-20",
                Family::Older,
                200.0,
                1000.0,
                &[],
            )
        },
        Machine {
            marks: false,
            ..row(
                VENDOR,
                0x111c,
                "Silhouette SD",
                Family::Older,
                200.0,
                1000.0,
                &[],
            )
        },
        Machine {
            marks: false,
            ..row(
                VENDOR,
                0x111d,
                "Silhouette SD",
                Family::Older,
                200.0,
                1000.0,
                &[],
            )
        },
    ];

    /// The Portrait 3, which every job was planned for before there was a
    /// table, and which the pinned command literals are still written against.
    pub const PORTRAIT_3: Machine = Machine::ALL[0];
    /// The Portrait 4.
    pub const PORTRAIT_4: Machine = Machine::ALL[1];

    /// The machine with these USB ids, where Umber knows it.
    pub fn find(vendor: u16, product: u16) -> Option<&'static Machine> {
        Machine::ALL
            .iter()
            .find(|m| m.vendor == vendor && m.product == product)
    }

    /// Whether a vendor id is one a machine here answers to. Everything from
    /// such a vendor that is not in the table is a cutter Umber does not know.
    pub fn is_vendor(vendor: u16) -> bool {
        vendor == VENDOR || vendor == VENDOR_ALPHA
    }

    /// The mat a page of this size in millimetres goes on: the smallest that
    /// holds it, or the largest the machine takes where none does, since a
    /// sheet is stuck to the mat it has whether or not it overhangs. `None`
    /// for a machine that is never told about a mat.
    pub fn mat_for(&self, page_mm: (f32, f32)) -> Option<Mat> {
        self.mats
            .iter()
            .copied()
            .find(|m| m.holds(page_mm))
            .or(self.mats.last().copied())
    }

    /// Whether the machine is told which tool holder to use.
    pub fn selects_tool(&self) -> bool {
        self.holders > 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference's table, as literals: ids, names and widths. A row
    /// changed by accident is a blade sent somewhere else.
    #[test]
    fn the_table_is_these_machines() {
        let got: Vec<(u16, u16, &str, f32)> = Machine::ALL
            .iter()
            .map(|m| (m.vendor, m.product, m.name, m.width_mm))
            .collect();
        assert_eq!(
            got,
            [
                (0x0b4d, 0x113a, "Portrait 3", 203.0),
                (0x0b4d, 0x113f, "Portrait 4", 216.0),
                (0x0b4d, 0x1137, "Cameo 4", 304.8),
                (0x0b4d, 0x1138, "Cameo 4 Plus", 372.0),
                (0x0b4d, 0x1139, "Cameo 4 Pro", 600.0),
                (0x0b4d, 0x1140, "Cameo 5", 330.2),
                (0x0b4d, 0x1141, "Cameo 5 Plus", 372.0),
                (0x0b4d, 0x1146, "Cameo Pro Mk II", 609.0),
                (0x3844, 0x0001, "Cameo 5 Alpha", 330.2),
                (0x3844, 0x0002, "Cameo 5 Alpha Plus", 372.0),
                (0x0b4d, 0x112f, "Cameo 3", 304.8),
                (0x0b4d, 0x112b, "Cameo 2", 304.0),
                (0x0b4d, 0x1121, "Cameo", 304.0),
                (0x0b4d, 0x1132, "Portrait 2", 203.0),
                (0x0b4d, 0x1123, "Portrait", 206.0),
                (0x0b4d, 0x110a, "Craft Robo CC200-20", 200.0),
                (0x0b4d, 0x111a, "Craft Robo CC300-20", 200.0),
                (0x0b4d, 0x111c, "Silhouette SD", 200.0),
                (0x0b4d, 0x111d, "Silhouette SD", 200.0),
            ]
        );
    }

    #[test]
    fn no_two_machines_share_an_id_and_every_vendor_is_known() {
        for (i, a) in Machine::ALL.iter().enumerate() {
            assert!(Machine::is_vendor(a.vendor), "{}", a.name);
            for b in &Machine::ALL[i + 1..] {
                assert!(
                    (a.vendor, a.product) != (b.vendor, b.product),
                    "{} and {} share an id",
                    a.name,
                    b.name
                );
            }
            assert_eq!(Machine::find(a.vendor, a.product), Some(a));
        }
        assert_eq!(Machine::find(VENDOR, 0xffff), None);
        // An Alpha's product id means nothing under the other vendor.
        assert_eq!(Machine::find(VENDOR, 0x0001), None);
        assert!(!Machine::is_vendor(0x04b8));
    }

    #[test]
    fn the_two_portraits_are_where_the_constants_say() {
        assert_eq!(Machine::PORTRAIT_3.name, "Portrait 3");
        assert_eq!(Machine::PORTRAIT_4.name, "Portrait 4");
    }

    /// The rules the reference states as lists of ids, checked row by row.
    #[test]
    fn what_differs_follows_the_family() {
        for m in &Machine::ALL {
            let portrait_34 = m.product == 0x113a || m.product == 0x113f;
            let (two_tools, mat, speed) = match m.family {
                Family::Cameo4 => (!portrait_34, true, 30),
                Family::Cameo3 => (true, true, 10),
                Family::Older => (false, false, 10),
            };
            assert_eq!(m.selects_tool(), two_tools, "{}", m.name);
            assert_eq!(!m.mats.is_empty(), mat, "{}", m.name);
            assert_eq!(m.max_speed, speed, "{}", m.name);
            assert_eq!(m.max_pressure, 33, "{}", m.name);
            let autoblade = match m.family {
                Family::Cameo4 | Family::Cameo3 => true,
                Family::Older => m.name == "Portrait 2",
            };
            assert_eq!(m.autoblade, autoblade, "{}", m.name);
            assert!(m.width_mm >= 200.0 && m.length_mm >= 1000.0, "{}", m.name);
        }
    }

    #[test]
    fn the_mat_numbers_are_these() {
        let got: Vec<(u8, (f32, f32))> = Mat::ALL.iter().map(|m| (m.code(), m.inches())).collect();
        assert_eq!(
            got,
            [
                (1, (12.0, 12.0)),
                (2, (12.0, 24.0)),
                (3, (8.0, 12.0)),
                (8, (15.0, 15.0)),
                (9, (24.0, 24.0)),
                (11, (8.5, 12.0)),
            ]
        );
        // The arms above index every variant; a seventh has to be placed.
        for (i, m) in Mat::ALL.iter().enumerate() {
            let at = match m {
                Mat::Cameo12x12 => 0,
                Mat::Cameo12x24 => 1,
                Mat::Portrait8x12 => 2,
                Mat::CameoPlus15x15 => 3,
                Mat::CameoPro24x24 => 4,
                Mat::Portrait8_5x12 => 5,
            };
            assert_eq!(at, i);
            assert!(m.label().ends_with("inch"));
        }
    }

    #[test]
    fn a_page_goes_on_the_smallest_mat_that_holds_it() {
        let letter = (215.9, 279.4);
        let a4 = (210.0, 297.0);
        // The Portrait 4's own mat holds both.
        assert_eq!(
            Machine::PORTRAIT_4.mat_for(letter),
            Some(Mat::Portrait8_5x12)
        );
        assert_eq!(Machine::PORTRAIT_4.mat_for(a4), Some(Mat::Portrait8_5x12));
        // A4 overhangs the Portrait 3's, and that is still the mat it is on.
        assert!(!Mat::Portrait8x12.holds(a4));
        assert_eq!(Machine::PORTRAIT_3.mat_for(a4), Some(Mat::Portrait8x12));
        // A Cameo takes the short mat for a short page and the long for a long.
        let cameo = Machine::find(VENDOR, 0x1137).unwrap();
        assert_eq!(cameo.mat_for(a4), Some(Mat::Cameo12x12));
        assert_eq!(cameo.mat_for((300.0, 500.0)), Some(Mat::Cameo12x24));
        assert_eq!(cameo.mat_for((300.0, 900.0)), Some(Mat::Cameo12x24));
        // An older machine is told about none.
        let old = Machine::find(VENDOR, 0x1132).unwrap();
        assert_eq!(old.mat_for(a4), None);
    }
}
