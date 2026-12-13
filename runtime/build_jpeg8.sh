#!/bin/sh
set -eu
out=$1
archive=$2
copyright_out=$3

mkdir -p /tmp/jpeg "/out/$(dirname "$out")" "/out/$(dirname "$copyright_out")"
tar -xzf "/in/$archive" -C /tmp/jpeg --strip-components=1
cmake -S /tmp/jpeg -B /tmp/build -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_C_FLAGS='-ffile-prefix-map=/tmp/jpeg/=libjpeg-turbo/' \
    -DCMAKE_SKIP_RPATH=ON -DENABLE_SHARED=ON -DENABLE_STATIC=OFF \
    -DWITH_JPEG8=ON -DWITH_TURBOJPEG=OFF -DWITH_JAVA=OFF -DWITH_TESTS=OFF
cmake --build /tmp/build --target djpeg --parallel 4
strip --strip-unneeded -o "/out/$out" /tmp/build/libjpeg.so.8

readelf -dW "/out/$out" | grep -F '(SONAME)' | grep -F '[libjpeg.so.8]'
readelf --dyn-syms -W "/out/$out" | grep -F 'jpeg_CreateDecompress@@LIBJPEG_8.0'
LD_LIBRARY_PATH="/out/$(dirname "$out")" /tmp/build/djpeg -dct int -scale 1/2 -nosmooth -ppm \
    -outfile /tmp/test.ppm /tmp/jpeg/testimages/testorig.jpg
echo 'e692a315cea26b988c8e8b29a5dbcd81  /tmp/test.ppm' | md5sum -c -

{
    printf 'libjpeg-turbo 3.1.3 (libjpeg.so.8)\n'
    printf 'This software is based in part on the work of the Independent JPEG Group.\n\n'
    cat /tmp/jpeg/LICENSE.md /tmp/jpeg/README.ijg
} > "/out/$copyright_out"
