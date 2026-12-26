# Measure text capture on Linux

Use Python 3 and an existing release CLI. A shell fixture checks the complete
ADB argument list and replays local threadtime bytes into a bounded dump.
The timings include startup, replay and buffered file writes. Device encoding,
USB transfer, GUI work and durable storage are outside this measurement.

~~~sh
python3 -B -m unittest discover -s tools -p 'test_transport_benchmark.py'
python3 -B tools/transport-benchmark.py --cli target/release/ciallogcat-cli \
  --output-dir target/ciallogcat-capture-smoke --smoke
~~~

Choose a new output directory for every run. Smoke mode checks 64 short and
32 long messages with one measured round. Use the full cases for performance
comparisons. They contain 50,000 messages of 128 bytes and 20,000 of 2,048 bytes.

~~~sh
python3 -B tools/transport-benchmark.py --cli target/release/ciallogcat-cli \
  --baseline-cli /path/to/frozen-cli --trials 7 \
  --output-dir target/ciallogcat-capture-paired
~~~

The optional baseline must accept the same dump flags and write native text
schema 3. Both executables receive identical inputs. The runner alternates
their order, excludes one warmup and calculates medians across successful
measured runs. The default is five rounds and the accepted range is 1–10.

Add `--summary-only` to print a single final JSON summary, including the report
path and success flag. This keeps all measurements and the same exit status.

Read the per-run journal in **runs.jsonl** and the aggregate in **report.json**.
The runner checks every replay line, decoded field, sequence and provenance,
then validates finalization, scope, status and both executable hashes. A timeout
or failed check makes the run fail even if the remaining samples look good.
It keeps the final artifacts, failures, stdout and stderr for inspection.

Wall time includes reaping the process. CPU time includes children reaped by
the CLI. The runner samples the CLI's own resident memory every 5 ms and reports
the kernel's maximum RSS separately. Very short runs can have no samples.
