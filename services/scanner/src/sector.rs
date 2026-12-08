//! A row's sector, read from its SIC code (the scanner filter bar, operator
//! 2026-12-07 after the Signal8 review).
//!
//! Massive sends a four-digit SIC code and no sector. The SEC's own grouping
//! of SIC codes (its review offices) is not a market sector: it files
//! semiconductors (3674) under Manufacturing and medical devices under
//! Industrial Applications. So the board maps SIC ranges onto the eleven
//! sectors traders read (the Morningstar names Signal8 and Yahoo show),
//! most specific range first. This is our mapping, not a vendor's, and the
//! page labels it "from SIC" for that reason. A code it does not place is
//! `None`, never a guess.

/// The sector for a four-digit SIC code, or `None` when the code does not
/// parse or no range here places it.
pub fn sector_of(sic: &str) -> Option<&'static str> {
    let c: u32 = sic.trim().parse().ok()?;
    let s = match c {
        // Specific codes that sit inside a broader range of another sector.
        6770 => "Blank check",
        6324 => "Healthcare",
        6798 | 6500..=6599 => "Real Estate",
        1531 => "Consumer Cyclical",
        2833..=2836 | 3826 | 3841..=3851 | 5047 | 5122 | 8000..=8099 | 8731 | 8300..=8399 => {
            "Healthcare"
        }
        1220..=1241
        | 1300..=1389
        | 2900..=2999
        | 3533
        | 4610..=4619
        | 4922..=4925
        | 5171..=5172 => "Energy",
        3570..=3579
        | 3600
        | 3660..=3689
        | 3820..=3825
        | 3827..=3829
        | 3861
        | 5045
        | 5065
        | 7370..=7379 => "Technology",
        2700..=2799 | 4800..=4899 | 7810..=7829 => "Communication Services",
        4900..=4921 | 4926..=4949 | 4960..=4991 => "Utilities",
        2840..=2844
        | 100..=999
        | 2000..=2199
        | 5140..=5149
        | 5331
        | 5399
        | 5400..=5499
        | 5912
        | 8200..=8299 => "Consumer Defensive",
        1000..=1099
        | 1400..=1499
        | 2400..=2499
        | 2600..=2699
        | 2800..=2839
        | 2845..=2899
        | 3080..=3089
        | 3200..=3399 => "Basic Materials",
        2200..=2399
        | 2500..=2599
        | 3000..=3079
        | 3090..=3199
        | 3630..=3659
        | 3710..=3716
        | 3910..=3915
        | 3940..=3949
        | 5200..=5999
        | 7000..=7099
        | 7200..=7299
        | 7500..=7549
        | 7900..=7999 => "Consumer Cyclical",
        6000..=6799 => "Financial Services",
        1500..=1799
        | 3400..=3569
        | 3580..=3599
        | 3610..=3629
        | 3690..=3699
        | 3717..=3819
        | 3830..=3840
        | 3852..=3860
        | 3862..=3909
        | 3916..=3939
        | 3950..=3999
        | 4000..=4609
        | 4620..=4799
        | 4950..=4959
        | 5000..=5199
        | 7300..=7369
        | 7380..=7399
        | 8600..=8699
        | 8700..=8799
        | 8900..=8999 => "Industrials",
        _ => return None,
    };
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Well-known names' SIC codes as Massive and EDGAR give them.
    #[test]
    fn known_companies_land_in_their_sector() {
        let cases = [
            ("3674", "Technology"),             // NVDA, AMD: semiconductors
            ("7372", "Technology"),             // MSFT: prepackaged software
            ("3571", "Technology"),             // AAPL: computers
            ("2834", "Healthcare"),             // PFE: pharmaceuticals
            ("2836", "Healthcare"),             // biological products
            ("3841", "Healthcare"),             // medical instruments
            ("6324", "Healthcare"),             // UNH: medical service plans
            ("2911", "Energy"),                 // XOM: refining
            ("1311", "Energy"),                 // crude petroleum & natural gas
            ("6021", "Financial Services"),     // JPM: national banks
            ("6798", "Real Estate"),            // O: REITs
            ("1531", "Consumer Cyclical"),      // TOL: operative builders
            ("3711", "Consumer Cyclical"),      // motor vehicles
            ("5331", "Consumer Defensive"),     // WMT: variety stores
            ("2080", "Consumer Defensive"),     // beverages
            ("4813", "Communication Services"), // T: telephone
            ("4911", "Utilities"),              // DUK: electric services
            ("3721", "Industrials"),            // BA: aircraft
            ("2821", "Basic Materials"),        // DOW: plastics materials
            ("6770", "Blank check"),            // SPACs
        ];
        for (sic, want) in cases {
            assert_eq!(sector_of(sic), Some(want), "SIC {sic}");
        }
    }

    #[test]
    fn a_code_it_cannot_place_is_none() {
        assert_eq!(sector_of(""), None);
        assert_eq!(sector_of("abcd"), None);
        assert_eq!(sector_of("9995"), None, "non-operating establishments");
        assert_eq!(sector_of("0"), None);
    }

    /// More of the codes listed companies commonly carry, one per range
    /// that a mistyped bound would move.
    #[test]
    fn common_codes_across_the_ranges() {
        let cases = [
            ("6211", "Financial Services"),     // brokers and dealers
            ("6199", "Financial Services"),     // finance services
            ("4512", "Industrials"),            // airlines
            ("4953", "Industrials"),            // refuse systems
            ("7389", "Industrials"),            // business services
            ("5812", "Consumer Cyclical"),      // restaurants
            ("7011", "Consumer Cyclical"),      // hotels
            ("3714", "Consumer Cyclical"),      // motor vehicle parts
            ("7990", "Consumer Cyclical"),      // amusement and recreation
            ("8062", "Healthcare"),             // hospitals
            ("8731", "Healthcare"),             // commercial research
            ("3672", "Technology"),             // printed circuit boards
            ("3577", "Technology"),             // computer peripherals
            ("1040", "Basic Materials"),        // gold and silver ores
            ("2086", "Consumer Defensive"),     // soft drinks
            ("2844", "Consumer Defensive"),     // perfumes and cosmetics
            ("4922", "Energy"),                 // natural gas transmission
            ("4931", "Utilities"),              // electric and other services
            ("4841", "Communication Services"), // cable TV
            ("7812", "Communication Services"), // motion pictures
            ("6531", "Real Estate"),            // real estate agents
        ];
        for (sic, want) in cases {
            assert_eq!(sector_of(sic), Some(want), "SIC {sic}");
        }
        assert_eq!(sector_of("9721"), None, "public administration");
    }
}
