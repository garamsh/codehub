# ADR 0082: A file above 8 MiB is stored as FastCDC chunks listed by a chunk-list object

> Status: accepted; the chunk list as a file's address, its entry kinds, the boundaries as part of the format, and the server not reading chunks superseded by ADR-0113 for source
> Date: 2026-12-05

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

ADR 0011 reserves a tree entry for a chunked large file and leaves chunking open; ADR 0016 reserves entry kind `0x04` for it, rejected until specified. ADR 0023 uploads each object in one part, verified by the store against its address, and refuses a grant above a configured maximum (`CODEHUB_MAX_OBJECT_SIZE`, 1 GiB by default, at most S3's 5 GB single PUT), so a file above the maximum cannot be stored, and a small change to a large file stores a new copy of all of it. The parameters were left open in `source-control.md` and are settled here for the long-term final form (issue #336).

Content-defined chunking cuts a file where a rolling hash of its bytes meets a condition, so an insertion moves only the boundaries near it and the other chunks keep their addresses. FastCDC is the gear-hash form of it with normalised chunk sizes (Wen Xia et al., "The Design of Fast Content-Defined Chunking for Data Deduplication Based Storage Systems", IEEE Transactions on Parallel and Distributed Systems 31(9), 2020). The `fastcdc` crate 5.0.0 implements it in its `v2020` module and accepts a minimum chunk size from 64 bytes, an average up to 4 MiB and a maximum up to 16 MiB (its constants `MINIMUM_MIN`, `AVERAGE_MAX`, `MAXIMUM_MAX`, read on docs.rs on 2026-12-05).

Alternatives not taken:

- **Fixed-size chunks.** An insertion shifts every later boundary, so a small change still stores most of the file again.
- **Multipart upload of whole files.** The store then checks part checksums and not the object against its address (ADR 0023).
- **Chunking every file.** Most source files are smaller than one chunk, and a chunk list per file doubles their objects for nothing.
- **A chunked file's address as the SHA-256 of its whole content.** Neither the store nor the server could check it without reading every byte through the server (ADR 0015).
- **Chunks of a few kilobytes,** finer deduplication. Each chunk is one request to the store and one entry in the list; a 1 GiB file would take hundreds of thousands.

## Decision

**When a file is chunked**
- A file of at most 8 MiB (8 388 608 bytes) is one blob, as now. A larger file is stored only as chunks. This is part of the encoding, so a content has one form (ADR 0016).

**Chunking**
- Boundaries are FastCDC's of the `fastcdc` crate's `v2020` module, with normalisation level 1, a minimum chunk size of 512 KiB, an average of 2 MiB and a maximum of 8 MiB. Its gear table and boundary rule are part of format version 1: a crate upgrade that changes a boundary for the same input is a format change, and a fixed test vector of boundaries guards it.
- A chunk is a blob: no header, addressed by the SHA-256 of its bytes, uploaded and verified as any object.

**Encoding** (format version 1, extending ADR 0016)
- A new field type, `u64`: eight bytes, unsigned, big-endian.
- A new object kind, `0x04` chunk list: the header, then the file's size as `u64`, then a `list` of chunks, each a `u32` length and the chunk's `address`. The lengths add up to the size, the size is above 8 MiB, every length is at most 8 MiB, and every length but the last is at least 512 KiB.
- Entry kind `0x04` becomes chunked file and a new `0x05` chunked executable file, each followed by the chunk list's `address`, allowed wherever `0x01` and `0x02` are.
- A chunked file's content address, wherever one is named (a check's key, a diff, a listing), is its chunk list's address.

**Who checks what**
- Every writer of a tree, `ch` and the runner, chunks a file above 8 MiB.
- The server accepts a change, a write-back or an output tree naming a whole blob above 8 MiB nowhere, refuses a chunk list that breaks the rules above, and refuses one naming a chunk the store lacks. It does not read chunk bytes, so it does not check that the boundaries are FastCDC's.
- Data written before this decision is read as it is: a whole blob above 8 MiB already in history stays valid.
- `CODEHUB_MAX_OBJECT_SIZE` keeps bounding one object. A new `CODEHUB_MAX_FILE_SIZE`, 64 GiB by default, bounds a file's size, chunked or not.

**Reading and merging**
- A file listing and a draft answer a chunked file with its chunk list's address and grant; a client reads the list and downloads the chunks, with grants issued on the same `read` of the path.
- The landing merge and the diff treat a chunked file as binary, whatever its bytes: it is merged at path level (ADR 0017) and diffed as a marker.

## Consequences

- A file larger than one object can be stored, up to `CODEHUB_MAX_FILE_SIZE`.
- A small change to a large file stores the chunks around the change and a new chunk list, not a new copy.
- A client that chunks differently names the same content by a different address: storage is deduplicated less and the file shows as changed. Nothing else breaks, and nothing detects it.
- Text files above 8 MiB lose line merge and line diff.
- Garbage collection walks chunk lists to reach chunks (ADR 0083).

## Signs the decision was wrong

- Stores are dominated by request cost on chunk downloads, and a larger average is wanted.
- Deduplication across versions of large files is low in measurement, because changes are scattered rather than local.
- Text files above 8 MiB are common and their path-level conflicts block landings.
- The `fastcdc` crate changes its boundaries and the project cannot stay on the version that matches.
