WITH ranked AS (
    SELECT id,symbol,kind,signature,declaration_line,start_line,end_line,text,row_number() OVER (
        PARTITION BY declaration_line,symbol
        ORDER BY (declaration_line BETWEEN start_line AND end_line) DESC,start_line,end_line,id) AS position
    FROM {passages} WHERE root=$1 AND path=$2 AND declaration_line>0
)
SELECT {columns}
FROM ranked WHERE position=1 ORDER BY declaration_line,start_line,id
