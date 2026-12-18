FROM debian:bookworm-slim
WORKDIR /app
COPY cwallet-backend telegram waillet-smoke /usr/local/bin/
COPY COFFER-LICENSE ./
USER 10001:10001
CMD ["cwallet-backend"]
