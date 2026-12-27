-- Only the neighboring characters cross the database boundary. Rust applies
-- the same Unicode identifier rules to each non-overlapping literal match.
SELECT p.id,p.path,p.start_line,p.end_line, p.kind = 'code' AND EXISTS (
    SELECT 1 FROM call_occurrences c
    WHERE c.model = $3 AND c.root = p.root AND c.path = p.path AND c.name = $2
      AND p.start_byte < c.end_byte AND p.end_byte > c.start_byte
) AS calls_target, m.before_char, m.after_char
FROM {passages} p
CROSS JOIN LATERAL (
    SELECT
        CASE WHEN part = '' AND ord > 1 THEN right($2, 1)
             ELSE right(part, 1) END AS before_char,
        CASE WHEN lead(part) OVER w = '' AND lead(ord, 2) OVER w IS NOT NULL THEN left($2, 1)
             ELSE left(lead(part) OVER w, 1) END AS after_char
    FROM string_to_table(p.text, $2) WITH ORDINALITY AS pieces(part, ord)
    WINDOW w AS (ORDER BY ord)
) m
WHERE p.root = $1 AND strpos(p.text, $2) > 0 AND m.after_char IS NOT NULL
  AND (p.path, p.symbol, p.declaration_line) <> ($4, $2, $5)
ORDER BY p.path, p.start_line, p.end_line, p.id
