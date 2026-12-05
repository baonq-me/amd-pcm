// gpu_copy — pinned-memory PCIe load generator for validating amd-pcm-iio.
// Build: nvcc -O2 -o target/gpu_copy examples/gpu_copy.cu
// Usage: CUDA_DEVICE_ORDER=PCI_BUS_ID gpu_copy <cuda-dev> <h2d|d2h|bidir> <seconds> [MiB]
// Prints the achieved rate for the steady part of the run (first and last 0.5 s excluded).
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cuda_runtime.h>
#include <chrono>

#define CK(x) do { cudaError_t e = (x); if (e != cudaSuccess) { \
  fprintf(stderr, "%s: %s\n", #x, cudaGetErrorString(e)); return 1; } } while (0)

int main(int argc, char** argv) {
  if (argc < 4) { fprintf(stderr, "usage: %s dev h2d|d2h|bidir seconds [MiB]\n", argv[0]); return 2; }
  int dev = atoi(argv[1]);
  const char* mode = argv[2];
  double secs = atof(argv[3]);
  size_t n = (size_t)(argc > 4 ? atoi(argv[4]) : 256) << 20;
  bool up = strcmp(mode, "d2h") != 0, down = strcmp(mode, "h2d") != 0;
  CK(cudaSetDevice(dev));
  void *h1, *h2, *d1, *d2;
  CK(cudaMallocHost(&h1, n)); CK(cudaMallocHost(&h2, n));
  CK(cudaMalloc(&d1, n)); CK(cudaMalloc(&d2, n));
  memset(h1, 1, n); memset(h2, 2, n);
  cudaStream_t s1, s2; CK(cudaStreamCreate(&s1)); CK(cudaStreamCreate(&s2));
  using clk = std::chrono::steady_clock;
  auto t0 = clk::now();
  double up_b = 0, down_b = 0, steady_up = 0, steady_down = 0;
  double steady_t0 = -1, steady_t1 = 0;
  for (;;) {
    double t = std::chrono::duration<double>(clk::now() - t0).count();
    if (t >= secs) break;
    if (up) CK(cudaMemcpyAsync(d1, h1, n, cudaMemcpyHostToDevice, s1));
    if (down) CK(cudaMemcpyAsync(h2, d2, n, cudaMemcpyDeviceToHost, s2));
    CK(cudaStreamSynchronize(s1)); CK(cudaStreamSynchronize(s2));
    double t2 = std::chrono::duration<double>(clk::now() - t0).count();
    if (up) up_b += n;
    if (down) down_b += n;
    if (t >= 0.5 && t2 <= secs - 0.5) {
      if (steady_t0 < 0) steady_t0 = t;
      steady_t1 = t2;
      if (up) steady_up += n;
      if (down) steady_down += n;
    }
  }
  double st = steady_t1 - steady_t0;
  printf("dev=%d mode=%s steady_s=%.2f h2d_GBps=%.3f d2h_GBps=%.3f total_bytes=%.0f\n",
         dev, mode, st, st > 0 ? steady_up / st / 1e9 : 0, st > 0 ? steady_down / st / 1e9 : 0, up_b + down_b);
  return 0;
}
