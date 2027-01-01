"""DCAP admission checks shared by the bridge and vendored TDX verifiers."""

from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import dcap_qvl


async def verify_tdx_quote(quote_bytes: bytes) -> dcap_qvl.VerifiedReport:
    import dcap_qvl

    # 0.7.1 also verifies TD15Ex, whose extra fields have no session projection.
    quote = dcap_qvl.Quote.parse(quote_bytes)
    report = quote.report
    if not isinstance(report, (dcap_qvl.TdReport10, dcap_qvl.TdReport15)):
        raise ValueError("Unsupported TDX report type")

    # 0.3.13 extracted the FMSPC from an embedded PCK chain. Keep that
    # requirement before the new client can send an encrypted PPID to PCCS.
    if quote.cert_chain_pem_bytes() is None:
        raise ValueError("Failed to get FMSPC: Failed to get raw cert chain")

    # Preserve 0.3.13's reserved-bit checks. Only SEPT_VE_DISABLE, PKS and KL
    # survive both versions' masks. DCAP enforces SEPT_VE_DISABLE.
    allowed = (1 << 28) | (1 << 30) | (1 << 31)
    attributes = int.from_bytes(report.td_attributes, "little")
    if attributes & 0xff:
        raise ValueError("Debug mode is enabled")
    if attributes & ~allowed:
        raise ValueError("Reserved bits in TD attributes are set")

    return await dcap_qvl.get_collateral_and_verify(quote_bytes)
