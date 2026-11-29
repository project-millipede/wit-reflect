//! The order of registrations that share a place.
//!
//! Every mark in this file is part of one contract: all of them are linked
//! into this test program, and `Schema::from_registry` applies them together.

#![allow(dead_code, reason = "fixture items are reflected, never called")]

use std::error::Error;

use wit_reflect::{Schema, WitType};

/// Declares two marked types. Both marks report the file, line and column of
/// the call below, so only their names tell them apart.
macro_rules! declare_pair {
    () => {
        #[derive(WitType)]
        #[wit(interface = "pairs")]
        struct Earlier {
            value: u32,
        }

        #[derive(WitType)]
        #[wit(interface = "pairs")]
        struct Later {
            value: u32,
        }
    };
}

declare_pair!();

const EXPECTED_PAIRS_WIT: &str = "\
package example:pairs@0.1.0;

interface pairs {
  record earlier {
    value: u32,
  }

  record later {
    value: u32,
  }
}
";

/// Marks that one `macro_rules!` call produces are applied in the order of
/// their names. Without that rule the linker would decide, and the generated
/// files would differ between platforms.
#[test]
fn marks_that_share_a_place_are_ordered_by_name() -> Result<(), Box<dyn Error>> {
    let package_name = "example:pairs@0.1.0".parse()?;
    let schema = Schema::from_registry(package_name)?;

    let package = schema.resolve()?;

    assert_eq!(package.to_string(), EXPECTED_PAIRS_WIT);
    Ok(())
}
