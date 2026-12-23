use super::*;

#[test]
fn protocol_info_compatible() -> Result<(), ShellError> {
    let ver_1_2_3 = ProtocolInfo {
        protocol: Protocol::NuPlugin,
        version: "1.2.3".into(),
        features: vec![],
    };
    let ver_1_1_0 = ProtocolInfo {
        protocol: Protocol::NuPlugin,
        version: "1.1.0".into(),
        features: vec![],
    };
    assert!(ver_1_1_0.is_compatible_with(&ver_1_2_3)?);
    assert!(ver_1_2_3.is_compatible_with(&ver_1_1_0)?);
    Ok(())
}

#[test]
fn protocol_info_incompatible() -> Result<(), ShellError> {
    let ver_2_0_0 = ProtocolInfo {
        protocol: Protocol::NuPlugin,
        version: "2.0.0".into(),
        features: vec![],
    };
    let ver_1_1_0 = ProtocolInfo {
        protocol: Protocol::NuPlugin,
        version: "1.1.0".into(),
        features: vec![],
    };
    assert!(!ver_2_0_0.is_compatible_with(&ver_1_1_0)?);
    assert!(!ver_1_1_0.is_compatible_with(&ver_2_0_0)?);
    Ok(())
}

#[test]
fn protocol_info_compatible_with_nightly() -> Result<(), ShellError> {
    let ver_1_2_3 = ProtocolInfo {
        protocol: Protocol::NuPlugin,
        version: "1.2.3".into(),
        features: vec![],
    };
    let ver_1_1_0 = ProtocolInfo {
        protocol: Protocol::NuPlugin,
        version: "1.1.0-nightly.1".into(),
        features: vec![],
    };
    assert!(ver_1_1_0.is_compatible_with(&ver_1_2_3)?);
    assert!(ver_1_2_3.is_compatible_with(&ver_1_1_0)?);
    Ok(())
}

#[test]
fn features_decode_by_name() -> Result<(), rmp_serde::decode::Error> {
    #[derive(Serialize)]
    struct Named {
        name: &'static str,
    }
    let decode = |name| {
        let bytes = rmp_serde::to_vec_named(&Named { name }).expect("encode");
        rmp_serde::from_slice::<Feature>(&bytes)
    };
    assert!(matches!(decode("DateTimeZones")?, Feature::DateTimeZones));
    assert!(matches!(decode("LocalSocket")?, Feature::LocalSocket));
    // A feature from a newer peer reads as Unknown, as DateTimeZones does for an older one.
    assert!(matches!(decode("SomethingNewer")?, Feature::Unknown));
    Ok(())
}

#[test]
fn date_time_zones_are_a_default_feature() {
    let info = ProtocolInfo::default();
    assert!(info.supports_feature(&Feature::DateTimeZones));
    assert!(
        !ProtocolInfo {
            features: vec![Feature::Unknown],
            ..ProtocolInfo::default()
        }
        .supports_feature(&Feature::DateTimeZones)
    );
}
