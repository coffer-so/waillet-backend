FROM debian:bookworm-slim AS libs
FROM scratch
WORKDIR /app
COPY --from=libs /lib/x86_64-linux-gnu/libgcc_s.so.1 /lib/x86_64-linux-gnu/libm.so.6 /lib/x86_64-linux-gnu/libc.so.6 /lib/x86_64-linux-gnu/
COPY --from=libs /lib/x86_64-linux-gnu/ld-linux-x86-64.so.2 /lib64/ld-linux-x86-64.so.2
COPY --from=libs /etc/nsswitch.conf /etc/nsswitch.conf
ENV PATH=/usr/local/bin
COPY cwallet-backend telegram waillet-smoke /usr/local/bin/
COPY COFFER-LICENSE ./
USER 10001:10001
CMD ["cwallet-backend"]
