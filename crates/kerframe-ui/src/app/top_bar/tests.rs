use super::open_recent_metrics;
use super::{
    OpenRecentMetrics, TopMenuLayout, compute_top_menu_layout, point_in_safe_triangle,
    recent_row_labels,
};
use iced::{Point, Size};

#[test]
fn point_in_safe_triangle_accepts_inside_and_boundary_and_rejects_outside() {
    let points = [
        Point::new(100.0, 50.0),
        Point::new(300.0, 0.0),
        Point::new(300.0, 100.0),
    ];
    assert!(point_in_safe_triangle(Point::new(200.0, 50.0), &points));
    assert!(point_in_safe_triangle(Point::new(300.0, 50.0), &points));
    assert!(point_in_safe_triangle(Point::new(200.0, 25.0), &points));
    assert!(!point_in_safe_triangle(Point::new(100.0, 140.0), &points));
    assert!(!point_in_safe_triangle(Point::new(310.0, 50.0), &points));
    assert!(!point_in_safe_triangle(Point::new(50.0, 50.0), &points));
}

fn layout_for(viewport: Size) -> TopMenuLayout {
    compute_top_menu_layout(
        1.0,
        viewport,
        180.0,
        OpenRecentMetrics {
            width: 300.0,
            scroll_height: 120.0,
            height: 128.0,
        },
    )
}

#[test]
fn open_recent_layout_offsets_flips_and_mirrors_safe_triangle() {
    let right = layout_for(Size::new(1280.0, 800.0));
    assert!(!right.flipped);
    assert_eq!(right.file_menu.x, 6.0);
    assert_eq!(
        right.submenu.x,
        right.file_menu.x + right.file_menu.width - 1.0
    );
    assert_eq!(right.open_recent_row.y, right.submenu.y + 4.0);
    assert_eq!(
        right.triangle,
        [
            Point::new(right.submenu.x, right.submenu.y - 6.0),
            Point::new(
                right.submenu.x,
                right.submenu.y + right.submenu.height + 6.0
            ),
        ]
    );
    let row_anchor = Point::new(170.0, right.open_recent_row.y + 12.0);
    let right_triangle = right.triangle(row_anchor);
    assert_eq!(right_triangle.points[0], right_triangle.anchor);
    assert!(right_triangle.contains(Point::new(right.submenu.x - 10.0, right.submenu.y + 10.0)));

    let left = layout_for(Size::new(480.0, 800.0));
    assert!(left.flipped);
    assert_eq!(left.submenu.x + left.submenu.width, left.file_menu.x + 1.0);
    assert_eq!(
        left.triangle,
        [
            Point::new(left.submenu.x + left.submenu.width, left.submenu.y - 6.0),
            Point::new(
                left.submenu.x + left.submenu.width,
                left.submenu.y + left.submenu.height + 6.0
            ),
        ]
    );
    let left_triangle = left.triangle(Point::new(50.0, left.open_recent_row.y + 12.0));
    assert!(left_triangle.contains(Point::new(
        left.submenu.x + left.submenu.width + 13.0,
        left.submenu.y + 20.0
    )));
    assert!(!left_triangle.contains(Point::new(
        50.0,
        left.submenu.y + left.submenu.height + 80.0
    )));
}

#[test]
fn open_recent_layout_clamps_vertically_and_recovers_from_small_viewports() {
    let viewport = Size::new(1280.0, 180.0);
    let layout = layout_for(viewport);
    assert_eq!(layout.submenu.y, 46.0);
    assert_eq!(layout.submenu.y + layout.submenu.height, 174.0);
}

#[test]
fn recent_labels_use_project_name_and_shortened_path() {
    let (name, path) = recent_row_labels(std::path::Path::new(
        "/Users/editor/Projects/Film/cut.kerframe.json",
    ));
    assert_eq!(name, "cut.kerframe");
    assert_eq!(path, "…/Film/cut.kerframe.json");
    let (name, path) = recent_row_labels(std::path::Path::new("short.json"));
    assert_eq!(name, "short");
    assert_eq!(path, "short.json");
}
#[test]
fn open_recent_metrics_cap_width_and_scroll_height() {
    let rows: Vec<(String, String)> = (0..20)
        .map(|index| {
            (
                format!("very_long_project_name_{index}_that_exceeds_the_cap"),
                format!("/Users/editor/Projects/Film/cut_{index}.kerframe.json"),
            )
        })
        .collect();
    let metrics = open_recent_metrics(&rows, 1.0);
    assert_eq!(metrics.width, super::SUBMENU_MAX_WIDTH);
    assert_eq!(metrics.scroll_height, super::SUBMENU_MAX_HEIGHT);
    assert_eq!(metrics.height, super::SUBMENU_MAX_HEIGHT + 8.0);
    let empty = open_recent_metrics(&[], 1.0);
    assert!(empty.width >= super::SUBMENU_MIN_WIDTH);
    assert_eq!(empty.scroll_height, super::TOP_MENU_ITEM_HEIGHT);
}
