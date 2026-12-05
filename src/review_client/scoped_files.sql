SELECT root, path, hash FROM files WHERE model=$1 AND root=$2 ORDER BY path
