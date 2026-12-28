The agents that Egregore starts on this machine, and the processes they run, share one limit of {{cores}} of the machine's {{machine_cores}} CPU cores and {{memory_gib}} GiB of memory. Other agents use part of it, so you may have less.

- At the CPU limit, work slows down.
- At the memory limit, the kernel stops a process, usually a build or a test.
- Egregore set `CARGO_BUILD_JOBS` from your CPU limit.
- While the Egregore daemon runs, it tells you when the system stops one of your processes because memory ran out.
