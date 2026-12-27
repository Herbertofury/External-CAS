//! Head-only orthographic framing from the actual prepared Sim's bind rig.

use external_cas_animation::Rig;

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    min: [f32; 3],
    max: [f32; 3],
}

impl Bounds {
    pub(super) fn new(min: [f32; 3], max: [f32; 3]) -> Option<Self> {
        min.into_iter()
            .zip(max)
            .all(|(min, max)| min.is_finite() && max.is_finite() && max > min)
            .then_some(Self { min, max })
    }
}

pub(super) fn head_projection(rig: &Rig, bounds: Bounds) -> Result<[[f32; 4]; 4], String> {
    // Only exact role names in the loaded rig qualify. An unknown skeleton is
    // left without a cached preview instead of framing the entire body.
    let head = unique_bone(rig, "b__head__")?;
    let neck = unique_bone(rig, "b__neck__")?;
    let left = unique_bone(rig, "b__l_eye__")?;
    let right = unique_bone(rig, "b__r_eye__")?;
    let bind = rig.bind_pose().map_err(|error| error.to_string())?;
    if !descends(rig, head, neck) || !descends(rig, left, head) || !descends(rig, right, head) {
        return Err("The selected Sim rig has an unverified head, neck or eye hierarchy.".into());
    }
    let point = |index: usize| {
        bind.global[index]
            .transform_point([0.; 3])
            .map(|value| value as f32)
    };
    let eyes = midpoint(point(left), point(right));
    project_points(point(head), point(neck), eyes, bounds)
}

fn unique_bone(rig: &Rig, name: &str) -> Result<usize, String> {
    let mut matches = rig
        .bones
        .iter()
        .enumerate()
        .filter(|(_, bone)| bone.name.eq_ignore_ascii_case(name));
    let (index, _) = matches
        .next()
        .ok_or_else(|| format!("The selected rig has no {name} landmark."))?;
    if matches.next().is_some() {
        return Err(format!(
            "The selected rig has an ambiguous {name} landmark."
        ));
    }
    Ok(index)
}

fn descends(rig: &Rig, child: usize, parent: usize) -> bool {
    let mut index = child;
    while let Ok(next) = usize::try_from(rig.bones[index].parent_index) {
        if next == parent {
            return true;
        }
        index = next;
    }
    false
}

fn midpoint(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|axis| (a[axis] + b[axis]) * 0.5)
}

fn project_points(
    head: [f32; 3],
    neck: [f32; 3],
    eyes: [f32; 3],
    bounds: Bounds,
) -> Result<[[f32; 4]; 4], String> {
    let height = bounds.max[1] - bounds.min[1];
    let separation = head[1] - neck[1];
    let eye_depth = eyes[2] - head[2];
    let crown = bounds.max[1] - head[1];
    let landmarks_are_on_mesh = [head, neck, eyes].iter().all(|point| {
        point.iter().enumerate().all(|(axis, value)| {
            value.is_finite() && *value >= bounds.min[axis] && *value <= bounds.max[axis]
        })
    });
    if !landmarks_are_on_mesh
        || !height.is_finite()
        || !(0.008 * height..=0.2 * height).contains(&separation)
        || !(0.015 * height..=0.4 * height).contains(&crown)
        || eye_depth.abs() < separation * 0.025
        || (eyes[0] - head[0]).abs() > eye_depth.abs() * 0.7
    {
        return Err("The prepared Sim lacks a source-bound upright head silhouette.".into());
    }

    // GPU clipping below this plane excludes the body at every depth. An
    // orthographic view keeps the cut in world space, including long hair.
    let floor = neck[1] + separation * 0.3;
    let ceiling = bounds.max[1] + (bounds.max[1] - floor) * 0.12;
    let vertical_center = (ceiling + floor) * 0.5;
    let scale = 2. / (ceiling - floor);
    let face_direction = eye_depth.signum();
    let [near, far] = [bounds.min[2], bounds.max[2]];
    let depth_center = (near + far) * 0.5;
    let depth_scale = -face_direction / ((far - near) * 1.1);
    let horizontal_scale = face_direction * scale;
    let matrix = [
        [horizontal_scale, 0., 0., 0.],
        [0., scale, 0., 0.],
        [0., 0., depth_scale, 0.],
        [
            -eyes[0] * horizontal_scale,
            -vertical_center * scale,
            0.5 - depth_center * depth_scale,
            1.,
        ],
    ];
    if matrix.iter().flatten().any(|value| !value.is_finite()) {
        return Err("The head framing projection is non-finite.".into());
    }
    Ok(matrix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_animation::Bone;

    fn rig() -> Rig {
        let bone = |name: &str, parent_index, position| Bone {
            name: name.to_string(),
            name_bytes: name.as_bytes().to_vec(),
            opposing_index: -1,
            parent_index,
            hash: 0,
            flags: 0,
            position,
            orientation: [0., 0., 0., 1.],
            scale: [1.; 3],
        };
        Rig {
            version: 3,
            minor_version: 1,
            bones: vec![
                bone("b__ROOT__", -1, [0., 0., 0.]),
                bone("b__Neck__", 0, [0., 1.42, 0.]),
                bone("b__Head__", 1, [0., 0.1, 0.]),
                bone("b__L_Eye__", 2, [0.04, 0.1, 0.08]),
                bone("b__R_Eye__", 2, [-0.04, 0.1, 0.08]),
            ],
            chains: vec![],
            trailing: vec![],
            original: vec![],
            sha256: [0; 32],
            limitations: vec![],
        }
    }

    fn bounds() -> Bounds {
        Bounds::new([-0.75, 0., -0.2], [0.75, 1.8, 0.25]).unwrap()
    }

    #[test]
    fn portrait_projection_clips_body_at_every_depth() {
        let matrix = head_projection(&rig(), bounds()).unwrap();
        let clip = |point: [f32; 4], row| {
            (0..4)
                .map(|column| point[column] * matrix[column][row])
                .sum::<f32>()
        };
        for z in [-0.2, 0., 0.25] {
            assert!(clip([0., 1.42, z, 1.], 1) < -1.);
            assert!((-1. ..=1.).contains(&clip([0., 1.62, z, 1.], 1)));
            assert!((0. ..=1.).contains(&clip([0., 1.62, z, 1.], 2)));
        }
        assert!(clip([0., 1.62, 0.08, 1.], 2) < clip([0., 1.62, -0.08, 1.], 2));
    }

    #[test]
    fn portrait_projection_rejects_missing_ambiguous_and_wrong_rig() {
        let mut wrong = rig();
        wrong.bones[3].name = "unrelated".into();
        assert!(head_projection(&wrong, bounds()).is_err());
        let mut duplicate = rig();
        duplicate.bones.push(duplicate.bones[2].clone());
        assert!(head_projection(&duplicate, bounds()).is_err());
        let mut misplaced = rig();
        misplaced.bones[2].parent_index = 0;
        assert!(head_projection(&misplaced, bounds()).is_err());
        assert!(
            head_projection(&rig(), Bounds::new([-1., 0., -1.], [1., 1.5, 1.]).unwrap()).is_err()
        );
    }
}
