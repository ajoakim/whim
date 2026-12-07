//! Conformance matrix for every diagram family the vendored renderer claims.
//!
//! These tests use the public layout API only. They assert that parsing and
//! layout succeed, that every public geometry value is finite, and that an
//! unsupported or oversized source does not panic or produce invalid sizes.

use egui_mermaid::layout::{self, Diagram, Step};
use egui_mermaid::natural_size;

/// Eight units a character and sixteen a line, matching the crate's unit tests.
fn measure(text: &str) -> (f32, f32) {
    let lines: Vec<&str> = text.split('\n').collect();
    (
        lines
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0) as f32
            * 8.0,
        lines.len() as f32 * 16.0,
    )
}

fn parse(source: &str) -> Diagram {
    layout::parse(source, &measure)
}

fn finite(value: f32) -> bool {
    value.is_finite()
}

fn finite_point((x, y): (f32, f32)) -> bool {
    finite(x) && finite(y)
}

fn finite_rect((x0, y0, x1, y1): (f32, f32, f32, f32)) -> bool {
    finite(x0) && finite(y0) && finite(x1) && finite(y1) && x0 <= x1 && y0 <= y1
}

fn assert_natural_size(diagram: &Diagram) -> (f32, f32) {
    let (width, height) = natural_size(diagram).expect("drawable diagram has a natural size");
    assert!(
        finite(width) && finite(height) && width > 0.0 && height > 0.0,
        "invalid natural size {width} x {height}"
    );
    (width, height)
}

fn assert_flow_geometry(diagram: Diagram) -> layout::Flow {
    let (width, height) = assert_natural_size(&diagram);
    let Diagram::Flow(flow) = diagram else {
        panic!("expected a flow-based diagram, got {diagram:?}");
    };
    assert_eq!((width, height), flow.size);
    assert!(finite(flow.size.0) && finite(flow.size.1));
    assert!(flow.size.0 > 0.0 && flow.size.1 > 0.0);
    for node in &flow.nodes {
        assert!(
            finite(node.x) && finite(node.y) && finite(node.w) && finite(node.h),
            "node {} has invalid geometry",
            node.id
        );
        assert!(node.w > 0.0 && node.h > 0.0, "node {} is empty", node.id);
    }
    for edge in &flow.edges {
        assert!(!edge.points.is_empty(), "edge has no points");
        assert!(
            edge.points.iter().copied().all(finite_point),
            "edge has a non-finite point"
        );
    }
    for group in &flow.groups {
        assert!(finite_rect(group.rect), "group has an invalid rect");
    }
    flow
}

fn assert_sequence_geometry(diagram: Diagram) -> layout::Sequence {
    let Diagram::Sequence(sequence) = diagram else {
        panic!("expected a sequence diagram, got {diagram:?}");
    };
    assert!(finite(sequence.head) && finite(sequence.size.0) && finite(sequence.size.1));
    assert!(sequence.size.0 > 0.0 && sequence.size.1 > 0.0);
    assert!(!sequence.lanes.is_empty());
    for lane in &sequence.lanes {
        assert!(finite(lane.x) && finite(lane.w));
        assert!(lane.w > 0.0);
    }
    for step in &sequence.steps {
        match step {
            Step::Message { from, to, y, .. } => {
                assert!(finite(*from) && finite(*to) && finite(*y));
            }
            Step::Loop { x, y, .. } => assert!(finite(*x) && finite(*y)),
            Step::Note { rect, .. } => assert!(finite_rect(*rect)),
            Step::Frame { rect, sections, .. } => {
                assert!(finite_rect(*rect));
                assert!(sections.iter().all(|(y, _)| finite(*y)));
            }
        }
    }
    sequence
}

#[test]
fn flowchart_conformance() {
    let flow = assert_flow_geometry(parse(
        "flowchart TD\n  A[Start] --> B{Choice}\n  B -->|yes| C[Done]\n  B -->|no| A\n",
    ));
    assert_eq!(flow.nodes.len(), 3);
    assert_eq!(flow.edges.len(), 3);
}

#[test]
fn state_diagram_conformance() {
    let flow = assert_flow_geometry(parse(
        "stateDiagram-v2\n  [*] --> Still\n  Still --> Moving : push\n  Moving --> [*]\n",
    ));
    assert!(flow.nodes.len() >= 3);
    assert!(flow.edges.len() >= 3);
}

#[test]
fn class_diagram_conformance() {
    let flow = assert_flow_geometry(parse(
        "classDiagram\n  class Animal {\n    +String name\n    +eat()\n  }\n  Animal <|-- Duck\n  Duck ..> Pond\n",
    ));
    assert!(flow.nodes.iter().any(|node| node.label.contains("+eat()")));
}

#[test]
fn er_diagram_conformance() {
    let flow = assert_flow_geometry(parse(
        "erDiagram\n  CUSTOMER ||--o{ ORDER : places\n  ORDER {\n    int id PK\n    string note\n  }\n",
    ));
    assert!(
        flow.nodes
            .iter()
            .any(|node| node.label.contains("int id PK"))
    );
}

#[test]
fn mindmap_conformance() {
    let flow = assert_flow_geometry(parse(
        "mindmap\n  root((Plan))\n    Build\n      Kernels\n    Test\n",
    ));
    assert_eq!(flow.nodes.len(), 4);
    assert_eq!(flow.edges.len(), 3);
}

#[test]
fn sequence_conformance() {
    let sequence = assert_sequence_geometry(parse(
        "sequenceDiagram\n  participant A as Alice\n  actor B as Bob\n  A->>B: Hello\n  B-->>A: Hi\n  loop Every minute\n    A->>A: think\n  end\n  Note over A,B: both\n",
    ));
    assert_eq!(sequence.lanes.len(), 2);
    assert!(sequence.steps.len() >= 3);
}

#[test]
fn pie_conformance() {
    let diagram = parse("pie title Pets\n  \"Dogs\" : 386\n  \"Cats\" : 85.5\n");
    assert_natural_size(&diagram);
    let Diagram::Pie(pie) = diagram else {
        panic!("expected a pie diagram");
    };
    assert_eq!(pie.title, "Pets");
    assert_eq!(pie.slices.len(), 2);
}

#[test]
fn gantt_conformance() {
    let diagram = parse(
        "gantt\n  title Release\n  dateFormat YYYY-MM-DD\n  section Build\n  Design :done, a1, 2026-01-01, 10d\n  Code :active, a2, after a1, 2w\n  Ship :milestone, m1, after a2, 0d\n",
    );
    let (width, height) = assert_natural_size(&diagram);
    let Diagram::Gantt(gantt) = diagram else {
        panic!("expected a Gantt diagram");
    };
    assert_eq!(gantt.size, (width, height));
    assert_eq!(gantt.bars.len(), 3);
    for bar in &gantt.bars {
        assert!(
            finite_rect(bar.rect),
            "bar {} has an invalid rect",
            bar.label
        );
    }
    assert!(gantt.ticks.iter().all(|(x, _)| finite(*x)));
    assert!(
        gantt
            .sections
            .iter()
            .all(|(_, top, bottom)| finite(*top) && finite(*bottom) && top <= bottom)
    );
}

#[test]
fn journey_conformance() {
    let diagram = parse(
        "journey\n  title My day\n  section Morning\n    Make tea: 5: Me\n    Commute: 2: Me, Cat\n  section Evening\n    Read: 4: Me\n",
    );
    let (width, height) = assert_natural_size(&diagram);
    let Diagram::Journey(journey) = diagram else {
        panic!("expected a journey diagram");
    };
    assert_eq!(journey.size, (width, height));
    assert_eq!(journey.tasks.len(), 3);
    assert!(
        journey
            .sections
            .iter()
            .all(|(_, x0, x1)| finite(*x0) && finite(*x1) && x0 <= x1)
    );
    assert!(journey.tasks.iter().all(|task| finite(task.x)));
    assert!(finite(journey.scores.0) && finite(journey.scores.1));
}

#[test]
fn git_conformance() {
    let diagram = parse(
        "gitGraph\n  commit\n  commit id: \"A\"\n  branch develop\n  checkout develop\n  commit\n  checkout main\n  merge develop\n",
    );
    let (width, height) = assert_natural_size(&diagram);
    let Diagram::Git(git) = diagram else {
        panic!("expected a git diagram");
    };
    assert_eq!(git.size, (width, height));
    assert_eq!(git.lanes.len(), 2);
    assert!(git.commits.len() >= 4);
    assert!(git.lanes.iter().all(|(_, y)| finite(*y)));
    assert!(git.commits.iter().all(|commit| finite_point(commit.at)));
    assert!(git.lines.iter().all(|(from, to, lane)| finite_point(*from)
        && finite_point(*to)
        && *lane < git.lanes.len()));
}

#[test]
fn unsupported_diagram_falls_back_without_a_size() {
    let diagram = parse("quadrantChart\n  title Reach\n  x-axis Low --> High\n");
    assert_eq!(natural_size(&diagram), None);
    assert!(matches!(&diagram, Diagram::Unsupported(kind) if kind == "quadrantChart"));
}

#[test]
fn oversized_flowchart_remains_finite() {
    let mut source = String::from("flowchart LR\n");
    let mut index = 0;
    while source.len() < 32 * 1024 {
        let label = format!(
            "Node {index} with a deliberately long label used to make this source at least 32 KiB"
        );
        source.push_str(&format!(
            "N{index}[{label}] --> N{}[Next {index}]\n",
            index + 1
        ));
        index += 1;
    }
    assert!(
        source.len() >= 32 * 1024,
        "source is only {} bytes",
        source.len()
    );
    let flow = assert_flow_geometry(parse(&source));
    assert!(flow.nodes.len() >= 120);
    assert!(flow.edges.len() >= 120);
}
