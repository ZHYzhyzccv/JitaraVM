# Local disk I/O diagnostics

`DiskIoBenchmark` measures local read paths for RAW/IMG/BIN files and the supported read-only QCOW2 subset. It reports sequential throughput and random-read average/P50/P95 latency.

Results can be influenced by Android/Linux page cache, device temperature, storage encryption, and current system load. The benchmark does not measure Guest NVMe queue performance, Windows boot time, uncached physical-media performance, or the complete VM storage path.
