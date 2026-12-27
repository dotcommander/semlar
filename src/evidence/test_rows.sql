WITH target_symbols AS (
    SELECT DISTINCT symbol FROM {passages}
    WHERE root=$1 AND path=$2 AND declaration_line>0 AND symbol<>''
), definitions AS (
    SELECT p.symbol,p.path,p.declaration_line FROM target_symbols s
    JOIN {passages} p ON p.symbol=s.symbol AND p.root=$1
    WHERE p.declaration_line>0
    GROUP BY p.symbol,p.path,p.declaration_line
), unambiguous AS (
    SELECT symbol FROM definitions GROUP BY symbol HAVING count(*)=1
), callers AS (
    SELECT DISTINCT u.symbol AS target,p.path,p.symbol,p.declaration_line
    FROM unambiguous u
    JOIN call_occurrences c ON c.name=u.symbol AND c.root=$1 AND c.model=$3
    JOIN {passages} p ON p.root=c.root AND p.path=c.path AND p.start_byte < c.end_byte AND p.end_byte > c.start_byte
    WHERE p.kind='test' AND p.declaration_line>0
), ranked_tests AS (
    SELECT c.target,p.id,p.root,p.path,p.symbol,p.kind,p.signature,p.declaration_line,p.start_line,p.end_line,p.text,row_number() OVER (
        PARTITION BY c.target,p.path,p.symbol,p.declaration_line
        ORDER BY (p.declaration_line BETWEEN p.start_line AND p.end_line) DESC,p.start_line,p.end_line,p.id) AS position
    FROM callers c JOIN {passages} p
    ON p.root=$1 AND p.path=c.path AND p.symbol=c.symbol
    AND p.declaration_line=c.declaration_line AND p.kind='test'
)
SELECT {columns} FROM ranked_tests WHERE position=1
ORDER BY target,path,declaration_line,start_line,id
