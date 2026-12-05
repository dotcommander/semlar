WITH matches AS (
    SELECT c.id, c.root, c.path, c.target, c.start_byte, c.end_byte, c.declaration_id
    FROM call_occurrences c
    WHERE c.model = $1 AND (c.name = $2 OR c.target = $2)
      AND ($3::text IS NULL OR c.root = $3)
    ORDER BY c.root COLLATE "C", c.path COLLATE "C", c.start_byte, c.end_byte
    LIMIT $4
), shown AS (
    SELECT matches.*, count(*) OVER () AS matched_count FROM matches
    ORDER BY root COLLATE "C", path COLLATE "C", start_byte, end_byte
    LIMIT $5
)
SELECT c.*, f.source_sha256,
       d.name AS decl_name, d.kind AS decl_kind,
       d.start_byte AS decl_start, d.end_byte AS decl_end,
       d.body_start_byte, d.body_end_byte,
       p.id AS passage_id, p.start_byte AS passage_start, p.end_byte AS passage_end,
       p.start_line, p.end_line, p.text
FROM shown c
JOIN files f ON f.model = $1 AND f.path = c.path
LEFT JOIN file_declarations d ON d.id = c.declaration_id
LEFT JOIN {passages} p ON p.root = c.root AND p.path = c.path
    AND p.start_byte < c.end_byte AND p.end_byte > c.start_byte
ORDER BY c.root COLLATE "C", c.path COLLATE "C", c.start_byte, c.end_byte, p.start_byte
