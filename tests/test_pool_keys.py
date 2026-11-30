import unittest

from algo_trading.deployment.pool_keys import keccak256, univ4_pool_id


class PoolKeyTests(unittest.TestCase):
    def test_keccak256_matches_known_digests(self) -> None:
        # Ethereum's empty hash, and a function selector's source.
        self.assertEqual(
            keccak256(b"").hex(),
            "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470",
        )
        self.assertEqual(keccak256(b"transfer(address,uint256)").hex()[:8], "a9059cbb")

    def test_keccak256_pads_across_block_edges(self) -> None:
        # Inputs either side of the 136-byte rate each hash distinctly.
        digests = {keccak256(bytes(length)).hex() for length in (134, 135, 136, 137, 272)}
        self.assertEqual(len(digests), 5)

    def test_univ4_pool_id_is_the_hash_of_its_key(self) -> None:
        # MON/USDC 0.05% on Monad.
        self.assertEqual(
            univ4_pool_id(
                currency0="0x0000000000000000000000000000000000000000",
                currency1="0x754704bc059f8c67012fed69bc8a327a5aafb603",
                fee=500,
                tick_spacing=10,
                hooks="0x0000000000000000000000000000000000000000",
            ),
            "0x18a9fc874581f3ba12b7898f80a683c66fd5877fd74b26a85ba9a3a79c549954",
        )

    def test_a_malformed_address_is_refused(self) -> None:
        with self.assertRaises(ValueError):
            univ4_pool_id(currency0="0x1", currency1="0x" + "0" * 40, fee=1, tick_spacing=1, hooks="0x" + "0" * 40)


if __name__ == "__main__":
    unittest.main()
