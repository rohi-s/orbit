P=/sys/class/powercap/intel-rapl/intel-rapl:0/energy_uj
watts() { a=$(cat $P); sleep $1; b=$(cat $P); echo "scale=1; ($b-$a)/1000000/$1" | bc; }
echo "  idle (10s):        $(watts 10) W"
# Run whisper in a loop while sampling.
cd /opt/orbit-voice
nohup ./venv/bin/python - >/tmp/load.log 2>&1 <<'PY' &
import numpy as np, time
from faster_whisper import WhisperModel
m = WhisperModel("small", device="cpu", compute_type="int8", cpu_threads=6)
sr=16000; t=np.arange(int(sr*5))/sr
a=(0.3*np.sin(2*np.pi*150*t)+0.2*np.sin(2*np.pi*500*t)).astype(np.float32)
end=time.time()+40
while time.time()<end:
    list(m.transcribe(a, beam_size=1, language="en")[0])
PY
sleep 20
echo "  transcribing (10s): $(watts 10) W"
echo "  freq under load:    $(( $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq)/1000 )) MHz"
wait
sleep 3
echo "  back to idle (8s):  $(watts 8) W"
