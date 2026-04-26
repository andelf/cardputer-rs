# GPS NMEA UART Overflow Notes

## Scope

This note records the bring-up issues around the GPS NMEA demo:

- [src/bin/gps_nmea_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/gps_nmea_demo.rs:1)

The main problem during this round was continuous `UART` receive overflow while reading NMEA data from an official M5 GPS module on `UART1`.

## Observable Failures

The broken versions showed several stages of failure:

1. The earliest version panicked with:

```text
panicked at src/bin/gps_nmea_demo.rs:177:18:
GPS UART read failed: FifoOverflowed
```

2. After the panic was removed, the screen frequently showed `UART ERR` or `frame format`.

3. With detailed logging enabled, the module first produced repeated binary garbage plus `GlitchOccurred`:

```text
INFO - gps rx len=19 bytes=49 04 29 38 BB 29 04 29 95 29 3D 29 AA 18 29 6D 0C 3D 80
WARN - gps uart err GlitchOccurred partial=...
```

4. After the baud rate was corrected, the module started producing valid NMEA lines, but `FifoOverflowed` still appeared:

```text
INFO - gps line $GNRMC,,V,,,,,,,,,,N,V*37
INFO - gps line $GNVTG,,,,,,,,,N*2E
INFO - gps line $GNGGA,,,,,,0,00,25.5,,,,,,*64
INFO - gps line $GNGSA,A,1,,,,,,,,,,,,,25.5,25.5,25.5,1*01
WARN - gps uart overflow
```

5. The module also reported antenna state:

```text
INFO - gps line $GPTXT,01,01,01,ANTENNA OPEN*25
```

That message explains why there was no actual position fix during the test, but it does not explain the UART overflow.

## Root Cause Chain

The failure was a combination of several separate issues.

### 1. Wrong baud rate during early tests

The initial `9600` baud configuration did not match the connected module. The actual incoming data looked like repeated binary noise plus `GlitchOccurred`.

After checking official M5 GPS module documentation, the code was switched to `115200`, which matches `Unit GPS v1.1` class modules. After that change, valid NMEA text started arriving.

This established that:

- wiring was fundamentally alive
- the module was transmitting
- the UART format and baud rate were now aligned well enough to decode NMEA

### 2. Overflow happened in the hardware RX FIFO, not in the heapless line buffer

`esp-hal` defines `RxError::FifoOverflowed` as a hardware UART FIFO overflow. This means the loss happens before application-level `String` buffers or the NMEA parser see the bytes.

That point matters because larger `heapless::String` capacities alone do not solve this class of error.

### 3. The RX hot path still contained expensive work

Several intermediate versions did too much work while bytes were arriving:

- per-read debug logging of raw received bytes
- line-by-line logging of every NMEA sentence
- parsing and UI updates coupled too closely to receive flow
- async state publication from the receive task

Even though GPS is a low-speed serial source, NMEA output arrives in bursts. Several sentences can be emitted back-to-back, and that burst can still overflow a small UART FIFO when the receive task pauses in the wrong place.

### 4. The UART wakeup threshold was too high

One version still used:

```rust
RxConfig::default().with_fifo_full_threshold(32)
```

That means the async read task could wake later than ideal for bursty sentence traffic. This is especially risky when the module sends a short group of NMEA sentences in rapid succession.

### 5. Screen redraw was a secondary issue

The demo also had visible screen flicker because it was clearing and redrawing directly to the LCD. That issue was real, but it was not the primary cause of UART overflow.

The display path was later changed to a framebuffer-style flow:

1. draw into RAM
2. `fill_contiguous` once

That improved visual flicker. The UART overflow still remained, which confirmed the receive path needed separate work.

## What Was Tried

These fixes were applied during the investigation:

1. Removed the panic on `FifoOverflowed`
2. Switched to async UART receive with `read_async`
3. Increased the temporary RX buffer size
4. Reduced redraw frequency
5. Converted screen rendering to framebuffer-style off-screen drawing
6. Added detailed raw-byte and line logging to identify actual incoming data
7. Corrected baud rate from `9600` to `115200`
8. Moved GPS receive into a dedicated async task
9. Replaced the per-line `Channel` handoff with a latest-state shared snapshot
10. Reduced UART FIFO threshold from `32` to `8`
11. Removed high-frequency raw-byte logging once the baud issue was confirmed

## What Each Attempt Proved

### Async receive was necessary

The original polling loop panicked and lost data easily. `read_async` was the right direction.

### Baud correction was necessary

The change to `115200` was decisive. Garbage bytes turned into standard NMEA text immediately.

### Framebuffer rendering improved UI behavior

The screen flicker dropped after switching to draw-in-RAM then flush-once rendering. This change improved the user experience and removed direct-LCD redraw as the main suspect.

### More buffer capacity helped less than expected

Larger application buffers made the code more tolerant of longer lines, but they did not remove the overflow. That result fits the `esp-hal` definition of `FifoOverflowed`.

### Dedicated RX task helped architecture

Splitting UART receive away from the UI was the correct structural move. It removed some scheduling pressure from the main loop.

### The remaining hot-path problem is still in the receive task

At the end of this round, overflow still appeared. The strongest current hypothesis is that the RX task still yields at the wrong time while publishing state:

- the task parses sentences
- then updates shared state through an async lock
- that publication step still contains `await`

That pattern can pause the receive task exactly while the next burst is entering the hardware FIFO.

## Current Best Explanation

The current best explanation is:

1. The GPS module outputs valid NMEA at `115200`
2. The ESP32-S3 UART FIFO is still overflowing during sentence bursts
3. The receive task still performs work that can suspend progress while new bytes arrive

The overflow frequency is therefore dominated by:

- UART FIFO wake timing
- any `await` in the RX hot path
- burst grouping of GPS sentences

The LCD update path is already one-shot framebuffer rendering and is no longer the primary bottleneck.

## Current Device State Observed

The module currently reports:

- valid NMEA traffic
- `V` navigation status
- `fix quality = 0`
- `GPTXT ... ANTENNA OPEN`

That means the transport path is partly working, while actual GPS fix acquisition is blocked by antenna state.

## Recommended Next Fix

The next fix should focus entirely on the RX hot path.

1. Remove every `await` from the critical receive-to-parse path
2. Publish parsed state through a synchronous critical-section snapshot swap
3. Lower `fifo_full_threshold` further, likely to `1`
4. Tune `RxConfig::timeout` so reads wake earlier during short bursts
5. Keep logging at summary level only while validating overflow behavior

The key rule for this demo is:

**the receive task must keep draining UART with minimal interruption, and all slower work must move out of that path.**
