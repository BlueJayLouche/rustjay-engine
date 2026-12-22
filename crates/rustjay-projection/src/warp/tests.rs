use super::*;

fn assert_matches_homography(b: &BezierWarp, corners: &[[f32; 2]; 4]) {
    let h = compute_forward_homography(&UNIT_SQUARE, corners);
    for p in &b.tessellate().points {
        let want = apply_homography(&h, p.uv);
        let d = (p.position[0] - want[0])
            .abs()
            .max((p.position[1] - want[1]).abs());
        assert!(
            d < 1e-5,
            "uv {:?}: got {:?}, want {:?}",
            p.uv,
            p.position,
            want
        );
    }
}

#[test]
fn straight_perspective_bezier_is_exact_corner_pin() {
    let corners = [[0.1, 0.05], [0.95, 0.2], [0.8, 0.9], [0.05, 0.7]];
    let mut b = BezierWarp::corner_pin(corners, 8);
    assert_matches_homography(&b, &corners);

    // Dragging a corner stays an exact corner-pin of the new quad.
    b.move_anchor(1, 1, [0.9, 0.95]);
    assert_matches_homography(&b, &[corners[0], corners[1], [0.9, 0.95], corners[3]]);

    // ...and so does a finer cage resampled from it.
    b.set_cage_subdivisions(4, 3);
    assert!(b.validate().is_ok());
    assert_matches_homography(&b, &[corners[0], corners[1], [0.9, 0.95], corners[3]]);
}

fn assert_same_surface(a: &BezierWarp, b: &BezierWarp) {
    let (fa, fb) = (a.surface(), b.surface());
    for i in 0..=20 {
        for j in 0..=20 {
            let (u, v) = (i as f32 / 20.0, j as f32 / 20.0);
            let (p, q) = (fa(u, v), fb(u, v));
            let d = (p[0] - q[0]).abs().max((p[1] - q[1]).abs());
            assert!(d < 1e-4, "({u}, {v}): {p:?} vs {q:?}");
        }
    }
}

#[test]
fn inserting_rows_and_cols_is_exact_and_removing_undoes_it() {
    let anchors = vec![
        [0.0, 0.0],
        [0.5, 0.05],
        [1.0, 0.0],
        [0.05, 0.5],
        [0.5, 0.5],
        [0.95, 0.55],
        [0.0, 1.0],
        [0.5, 0.9],
        [1.0, 1.0],
    ];
    for perspective in [false, true] {
        let mut b = BezierWarp::from_anchors(3, 3, anchors.clone(), 8, perspective);
        b.move_handle(true, 0, 0, 0, [0.2, -0.1], false);
        b.move_handle(false, 1, 2, 1, [1.1, 0.8], false);
        let original = b.clone();

        assert!(b.insert_col(0.3) && b.insert_row(0.8) && b.insert_col(0.62));
        assert!(!b.insert_col(0.62), "an existing column is not re-inserted");
        assert!(b.validate().is_ok());
        assert_eq!((b.anchor_cols, b.anchor_rows), (5, 4));
        assert_same_surface(&original, &b);

        let col = |b: &BezierWarp, u: f32| (0..5).find(|&c| b.col_u(c) == u).unwrap();
        assert!(b.remove_col(col(&b, 0.62)) && b.remove_col(col(&b, 0.3)));
        assert!(b.remove_row((0..4).find(|&r| b.row_v(r) == 0.8).unwrap()));
        assert!(!b.remove_col(0), "outer columns stay");
        assert_same_surface(&original, &b);
    }
}

#[test]
fn auto_smooth_keeps_corner_pins_exact_and_mirror_keeps_handles_collinear() {
    let corners = [[0.1, 0.05], [0.95, 0.2], [0.8, 0.9], [0.05, 0.7]];
    let mut b = BezierWarp::corner_pin(corners, 8);
    b.set_cage_subdivisions(4, 3);
    b.with_auto_smooth(|w| w.move_anchors(&[(2, 3)], [0.05, 0.02]));
    assert_matches_homography(&b, &[corners[0], corners[1], [0.85, 0.92], corners[3]]);

    let cross = |a: [f32; 2], p: [f32; 2], q: [f32; 2]| {
        let (x, y) = (sub2(p, a), sub2(q, a));
        (x[0] * y[1] - x[1] * y[0], x[0] * y[0] + x[1] * y[1])
    };
    // Dragging an inner anchor with auto-smooth leaves the row smooth through it.
    b.with_auto_smooth(|w| w.move_anchors(&[(1, 1)], [0.03, -0.04]));
    let (c, dot) = cross(b.anchor(1, 1), b.h_horiz[3][1], b.h_horiz[4][0]);
    assert!(c.abs() < 1e-6 && dot < 0.0, "kink at (1,1): cross {c}");

    // A mirrored handle drag swings the partner to stay collinear.
    b.move_handle(true, 1, 1, 0, [0.6, 0.3], true);
    let (c, dot) = cross(b.anchor(1, 1), b.h_horiz[4][0], b.h_horiz[3][1]);
    assert!(
        c.abs() < 1e-6 && dot < 0.0,
        "mirror broke at (1,1): cross {c}"
    );
}

#[test]
fn bezier_warp_mode_round_trips_and_loads_varda_shape() {
    let mode = WarpMode::Bezier(BezierWarp::corner_pin(UNIT_SQUARE, 4));
    let json = serde_json::to_string(&mode).unwrap();
    assert_eq!(serde_json::from_str::<WarpMode>(&json).unwrap(), mode);

    // varda files have no `perspective` field → bilinear.
    let varda = json.replace(",\"perspective\":true", "");
    let WarpMode::Bezier(b) = serde_json::from_str::<WarpMode>(&varda).unwrap() else {
        panic!("not bezier")
    };
    assert!(!b.perspective);
    assert!(b.is_identity());
}

#[test]
fn identity_mesh_positions_equal_uvs() {
    let mesh = WarpMesh::identity(4, 4);
    assert_eq!(mesh.points.len(), 16);
    assert!(mesh.is_identity());
}

#[test]
fn from_corners_creates_2x2_mesh() {
    let corners = [[0.1, 0.2], [0.9, 0.2], [0.9, 0.8], [0.1, 0.8]];
    let mesh = WarpMesh::from_corners(&corners);
    assert_eq!(mesh.cols, 2);
    assert_eq!(mesh.rows, 2);
    assert_eq!(mesh.points[0].position, corners[0]);
    assert_eq!(mesh.points[0].uv, [0.0, 0.0]);
}

#[test]
fn xyuv_csv_roundtrip() {
    let mesh = WarpMesh::identity(3, 3);
    let csv = mesh.to_xyuv_csv();
    let parsed = WarpMesh::from_xyuv_csv(&csv).unwrap();
    assert_eq!(parsed.cols, 3);
    assert_eq!(parsed.rows, 3);
    assert!(parsed.is_identity());
}

#[test]
fn identity_homography_is_identity_matrix() {
    let src = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let dst = src;
    let h = compute_forward_homography(&src, &dst);
    // Flat row-major 3×3: diagonal is indices 0, 4, 8.
    assert!((h[0] - 1.0).abs() < 1e-4);
    assert!((h[4] - 1.0).abs() < 1e-4);
    assert!((h[8] - 1.0).abs() < 1e-4);
}

#[test]
fn warp_mode_identity() {
    assert!(WarpMode::identity().is_identity());
    assert!(!WarpMode::corner_pin([[0.1, 0.0], [0.9, 0.0], [1.0, 1.0], [0.0, 1.0]]).is_identity());
}

#[test]
fn warp_identity_snapshot() {
    let (device, queue) = pollster::block_on(crate::test_harness::init_wgpu());
    let (_input_tex, input_view) =
        crate::test_harness::create_checkerboard_texture(&device, &queue);
    let (_output_tex, output_view) = crate::test_harness::create_output_texture(&device, 2, 2);

    let mesh = WarpMesh::identity(2, 2);
    let mut stage = WarpStage::from_mesh(&device, wgpu::TextureFormat::Rgba8Unorm, &mesh);
    crate::test_harness::run_stage(
        &device,
        &queue,
        &mut stage,
        &input_view,
        Some(&_input_tex),
        &output_view,
        [2, 2],
    );

    let pixels = crate::test_harness::readback_rgba8(&device, &queue, &_output_tex, 2, 2);
    // Identity warp should reproduce the checkerboard (linear sampling at pixel centers
    // on a matched-resolution texture is exact).
    assert_eq!(&pixels[0..4], &[255, 255, 255, 255]);
    assert_eq!(&pixels[4..8], &[0, 0, 0, 255]);
    assert_eq!(&pixels[8..12], &[0, 0, 0, 255]);
    assert_eq!(&pixels[12..16], &[255, 255, 255, 255]);
}

/// A gain scales the colour drawn, not its alpha: what KOVVBOJ's Master
/// Dim needs for a surface fed from a layer (kovvbojAV/kovvboj#60). Through
/// an identity warp (which blits until gained) and a corner-pin, by `render`
/// and by `render_over`; a crop keeps it, and back at 1.0 it's as it was.
#[test]
fn gain_scales_the_colour_drawn_not_its_alpha() {
    let (device, queue) = pollster::block_on(crate::test_harness::init_wgpu());
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let (src_tex, src) =
        crate::test_harness::create_solid_texture(&device, &queue, 4, 4, [200, 100, 50, 255]);
    let (out_tex, out) = crate::test_harness::create_output_texture(&device, 4, 4);
    let corner_pin = WarpMode::corner_pin([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
    for mode in [WarpMode::identity(), corner_pin] {
        let mut stage = WarpStage::from_mode(&device, format, &mode);
        let draw = |stage: &mut WarpStage, over: bool| {
            if over {
                let mut encoder = device.create_command_encoder(&Default::default());
                let vb = device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: 64,
                    usage: wgpu::BufferUsages::VERTEX,
                    mapped_at_creation: false,
                });
                let mut ctx = RenderCtx {
                    device: &device,
                    queue: &queue,
                    encoder: &mut encoder,
                    vertex_buffer: &vb,
                };
                stage.render_over(&mut ctx, &src, &out);
                queue.submit(std::iter::once(encoder.finish()));
            } else {
                crate::test_harness::run_stage(
                    &device,
                    &queue,
                    stage,
                    &src,
                    Some(&src_tex),
                    &out,
                    [4, 4],
                );
            }
            let px = crate::test_harness::readback_rgba8(&device, &queue, &out_tex, 4, 4);
            [px[0], px[1], px[2], px[3]]
        };
        let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 1);
        for (gain, expected) in [(0.5, [100, 50, 25, 255]), (0.0, [0, 0, 0, 255])] {
            stage.set_gain(&queue, gain);
            for over in [false, true] {
                let got = draw(&mut stage, over);
                assert!(near(got, expected), "gain {gain}, over {over}: {got:?}");
            }
        }
        stage.set_gain(&queue, 0.5);
        stage.set_uv_crop(&queue, &[0.0, 0.0, 1.0, 1.0]);
        assert!(
            near(draw(&mut stage, false), [100, 50, 25, 255]),
            "a crop keeps it"
        );
        stage.set_gain(&queue, 1.0);
        assert!(
            near(draw(&mut stage, false), [200, 100, 50, 255]),
            "1.0 is as it was"
        );
    }
}

/// Two surfaces on one projector: the second draw must land beside the
/// first, not clear it.
#[test]
fn render_over_layers_without_clearing() {
    let (device, queue) = pollster::block_on(crate::test_harness::init_wgpu());
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let (red_tex, red) =
        crate::test_harness::create_solid_texture(&device, &queue, 4, 4, [255, 0, 0, 255]);
    let (_green_tex, green) =
        crate::test_harness::create_solid_texture(&device, &queue, 4, 4, [0, 255, 0, 255]);
    let (out_tex, out) = crate::test_harness::create_output_texture(&device, 4, 4);

    let left = WarpMode::corner_pin([[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [0.0, 1.0]]);
    let right = WarpMode::corner_pin([[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]]);
    let mut first = WarpStage::from_mode(&device, format, &left);
    let mut second = WarpStage::from_mode(&device, format, &right);

    crate::test_harness::run_stage(
        &device,
        &queue,
        &mut first,
        &red,
        Some(&red_tex),
        &out,
        [4, 4],
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    let dummy_vb = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 64,
        usage: wgpu::BufferUsages::VERTEX,
        mapped_at_creation: false,
    });
    let mut ctx = RenderCtx {
        device: &device,
        queue: &queue,
        encoder: &mut encoder,
        vertex_buffer: &dummy_vb,
    };
    second.render_over(&mut ctx, &green, &out);
    queue.submit(std::iter::once(encoder.finish()));

    let px = crate::test_harness::readback_rgba8(&device, &queue, &out_tex, 4, 4);
    let row1 = 4 * 4;
    assert_eq!(&px[row1..row1 + 4], &[255, 0, 0, 255], "left survives");
    assert_eq!(
        &px[row1 + 12..row1 + 16],
        &[0, 255, 0, 255],
        "right drawn over"
    );
}

#[test]
fn warp_corner_pin_math() {
    let (device, queue) = pollster::block_on(crate::test_harness::init_wgpu());
    let (_input_tex, input_view) =
        crate::test_harness::create_solid_texture(&device, &queue, 4, 4, [255, 255, 255, 255]);
    let (_output_tex, output_view) = crate::test_harness::create_output_texture(&device, 4, 4);

    // Trapezoid: top edge narrower than bottom edge.
    let corners = [
        [0.25, 0.0], // TL
        [0.75, 0.0], // TR
        [1.0, 1.0],  // BR
        [0.0, 1.0],  // BL
    ];
    let mode = WarpMode::CornerPin { corners };
    let mut stage = WarpStage::from_mode(&device, wgpu::TextureFormat::Rgba8Unorm, &mode);
    crate::test_harness::run_stage(
        &device,
        &queue,
        &mut stage,
        &input_view,
        Some(&_input_tex),
        &output_view,
        [4, 4],
    );

    let pixels = crate::test_harness::readback_rgba8(&device, &queue, &_output_tex, 4, 4);

    // Top-left corner of the 4×4 output should be black (outside the trapezoid).
    assert_eq!(&pixels[0..4], &[0, 0, 0, 255]);

    // The center of the top row (x≈0.5) is inside the narrow top edge.
    let top_center = &pixels[8..12];
    assert!(
        top_center[0] > 200,
        "top-center should be white, got {:?}",
        top_center
    );

    // Bottom row spans the full width, so bottom-left should be white.
    let bottom_left = &pixels[(3 * 4 * 4)..(3 * 4 * 4 + 4)];
    assert!(
        bottom_left[0] > 200,
        "bottom-left should be white, got {:?}",
        bottom_left
    );
}
