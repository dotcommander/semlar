WITH target_symbols AS (
    SELECT DISTINCT symbol FROM {passages}
    WHERE root=$1 AND path=$2 AND declaration_line>0
), definitions AS (
    SELECT p.symbol,p.path,p.declaration_line FROM target_symbols s
    JOIN {passages} p ON p.symbol=s.symbol AND p.root=$1
    WHERE p.declaration_line>0
    GROUP BY p.symbol,p.path,p.declaration_line
)
SELECT symbol,count(*) FROM definitions GROUP BY symbol
