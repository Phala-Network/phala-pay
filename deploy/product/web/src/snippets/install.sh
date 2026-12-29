# Your server: Node.js, Bun, or Deno
npm install @phala/pay-server

# Your page: React
npm install @phala/pay @phala/pay-react viem

# Or a Python server
pip install phala-pay

# Then, in your server's environment:

# A restricted key, for this server only
export PHALA_PAY_API_KEY="ppay_rk_test_..."

# Your account, treasuries, and webhook keys:
# every address is checked against them
export PHALA_PAY_PINS="ppay_pins_v1..."
