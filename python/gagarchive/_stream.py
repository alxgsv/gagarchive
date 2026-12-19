"""Present blocks from the native decoder as a standard binary stream."""

from __future__ import annotations

import io
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from _typeshed import WriteableBuffer

    from ._native import Chunks


class EntryStream(io.RawIOBase):
    """Read one file. Its last block is delivered only after the digest check."""

    def __init__(self, chunks: Chunks) -> None:
        self._chunks = chunks
        self._block = memoryview(b"")

    def readable(self) -> bool:
        return True

    def readinto(self, buffer: WriteableBuffer, /) -> int:
        if self.closed:
            raise ValueError("I/O operation on closed file")
        if not self._block:
            self._block = memoryview(self._chunks.next() or b"")
        target = memoryview(buffer).cast("B")
        size = min(len(target), len(self._block))
        target[:size] = self._block[:size]
        self._block = self._block[size:]
        return size

    def close(self) -> None:
        if not self.closed:
            self._block = memoryview(b"")
            self._chunks.close()
        super().close()


def buffered(chunks: Chunks) -> io.BufferedReader:
    return io.BufferedReader(EntryStream(chunks), 64 << 10)
