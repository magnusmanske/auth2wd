#!/usr/bin/env bash
# Delopy and restart toolforge services
ssh login.toolforge.org 'become ac2wd bash -lc "cd ~/auth2wd/ && git pull && ./build.sh && ./restart.sh && echo \"OK\""'
