pub(super) fn print_searches(paths: &[String]) {
    for root in paths {
        let quoted = format!("'{}'", root.replace('\'', "'\\''"));
        println!(
            "\nSearch this checkout\n  semlar search 'What does this project do?' --root {quoted} --mode semantic --limit 1"
        );
    }
}
