/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * /usr/bin/cxxtest -- phase 4.3's proof: C++ on PrismOS.
 *
 * The C++ runtime is the one the roadmap asked for -- libstdc++ built for
 * x86_64-prismos with threads, over the shared libgcc -- and this program
 * checks that it WORKS on the kernel, in the three areas the roadmap names:
 *
 *   iostream    std::cout (everything below prints through it), formatting
 *               with <iomanip>, std::ostringstream / std::istringstream
 *   exceptions  throw / catch across frames, unwinding order (destructors),
 *               rethrow, catch(...), the standard exception types, RTTI,
 *               std::exception_ptr -- all of it rides libgcc_s.so's unwinder
 *   std::thread threads and joins, std::mutex, std::atomic, condition
 *               variables, thread_local (with a destructor), std::call_once,
 *               thread-safe function-local statics, std::async, exceptions
 *               thrown and caught concurrently (the per-thread exception
 *               globals are TLS in libstdc++.so), sleep_for / steady_clock
 *
 * Linked dynamically (PT_INTERP /lib/ld.so, DT_NEEDED libstdc++.so.6 +
 * libgcc_s.so.1 + libc.so).  Prints "cxxtest: N/N checks passed" and exits
 * 0 only when every check passed -- the line tests/boot_test.py waits for.
 */

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <exception>
#include <functional>
#include <future>
#include <iomanip>
#include <iostream>
#include <map>
#include <memory>
#include <mutex>
#include <sstream>
#include <stdexcept>
#include <string>
#include <thread>
#include <typeinfo>
#include <unordered_map>
#include <vector>

static int total, passed;

static void
check(bool ok, const char *what)
{
	total++;
	if (ok)
		passed++;
	std::cout << "cxxtest: " << (ok ? "ok  " : "FAIL") << ' ' << what << '\n';
}

/* ---- static initialisation: a constructor that ran before main ---------- */

namespace {
struct Global {
	int value;
	Global() : value(42) {}
};
Global global_object;
}

/* ---- exceptions ------------------------------------------------------------ */

static std::string unwind_log;

struct Tracer {
	char tag;
	explicit Tracer(char t) : tag(t) {}
	~Tracer() { unwind_log += tag; }
};

struct MyError : std::runtime_error {
	int code;
	MyError(const char *w, int c) : std::runtime_error(w), code(c) {}
};

static void
thrower(int depth)
{
	Tracer t('a' + depth);
	if (depth == 0)
		throw MyError("deep", 7);
	thrower(depth - 1);
}

static int
catch_int()
{
	try {
		throw 12345;
	} catch (int v) {
		return v;
	}
	return -1;
}

struct Base {
	virtual ~Base() {}
	virtual int id() const { return 1; }
};
struct Derived : Base {
	int id() const override { return 2; }
};

static void
test_exceptions()
{
	check(catch_int() == 12345, "exceptions: throw / catch of an int");

	unwind_log.clear();
	int code = 0;
	std::string what;
	try {
		thrower(3);
	} catch (const std::exception &e) {
		what = e.what();
		if (auto *m = dynamic_cast<const MyError *>(&e))
			code = m->code;
	}
	check(what == "deep" && code == 7,
	    "exceptions: derived error caught by its base, what() and payload intact");
	check(unwind_log == "abcd",
	    "exceptions: destructors run in unwinding order across four frames");

	bool rethrown = false;
	try {
		try {
			throw std::runtime_error("inner");
		} catch (...) {
			throw;
		}
	} catch (const std::runtime_error &e) {
		rethrown = std::string(e.what()) == "inner";
	}
	check(rethrown, "exceptions: catch (...) and a bare rethrow");

	bool out_of_range = false;
	try {
		std::vector<int> v(3);
		(void)v.at(99);
	} catch (const std::out_of_range &) {
		out_of_range = true;
	}
	check(out_of_range, "exceptions: std::vector::at throws std::out_of_range");

	bool bad_cast = false;
	try {
		Base b;
		(void)dynamic_cast<Derived &>(b);
	} catch (const std::bad_cast &) {
		bad_cast = true;
	}
	check(bad_cast, "exceptions: a failed dynamic_cast to a reference is std::bad_cast");

	Derived d;
	Base *bp = &d;
	check(dynamic_cast<Derived *>(bp) != nullptr && typeid(*bp) == typeid(Derived)
	    && bp->id() == 2, "RTTI: dynamic_cast and typeid see the dynamic type");

	std::exception_ptr ep;
	try {
		throw MyError("saved", 9);
	} catch (...) {
		ep = std::current_exception();
	}
	int saved = 0;
	try {
		std::rethrow_exception(ep);
	} catch (const MyError &e) {
		saved = e.code;
	}
	check(saved == 9, "exceptions: std::exception_ptr carries an exception out of its handler");

	int nested = 0;
	try {
		try {
			throw std::runtime_error("outer");
		} catch (...) {
			std::throw_with_nested(std::logic_error("wrapper"));
		}
	} catch (const std::logic_error &) {
		try {
			throw;
		} catch (const std::nested_exception &n) {
			try {
				n.rethrow_nested();
			} catch (const std::runtime_error &r) {
				nested = std::string(r.what()) == "outer";
			}
		}
	}
	check(nested == 1, "exceptions: std::throw_with_nested / rethrow_nested");
}

/* ---- iostream and the containers ------------------------------------------ */

static void
test_streams()
{
	std::ostringstream os;
	os << 42 << ' ' << std::hex << 255 << ' ' << std::dec << std::setw(6)
	   << std::setfill('0') << 7 << ' ' << std::fixed << std::setprecision(3) << 3.14159;
	check(os.str() == "42 ff 000007 3.142", "iostream: ostringstream, <iomanip> formatting");

	std::istringstream is("17 2.5 word");
	int i = 0;
	double f = 0;
	std::string w;
	is >> i >> f >> w;
	check(i == 17 && f == 2.5 && w == "word", "iostream: istringstream extraction");

	check(global_object.value == 42, "static init: a global constructor ran before main");

	std::vector<int> v{5, 3, 9, 1, 7};
	std::sort(v.begin(), v.end());
	std::map<std::string, int> m{{"b", 2}, {"a", 1}, {"c", 3}};
	std::unordered_map<int, std::string> um{{1, "one"}, {2, "two"}};
	std::function<int(int)> twice = [](int x) { return x * 2; };
	auto sp = std::make_shared<int>(21);
	auto sp2 = sp;
	check(v.front() == 1 && v.back() == 9 && m.begin()->first == "a"
	    && um.at(2) == "two" && twice(*sp2) == 42 && sp.use_count() == 2,
	    "containers: vector / map / unordered_map / function / shared_ptr");

	std::string s = "PrismOS";
	s += " + C++";
	check(s == "PrismOS + C++" && s.find("C++") == 10, "std::string: append and find");
}

/* ---- threads ---------------------------------------------------------------- */

static std::atomic<int> dtor_runs{0};

struct TlsProbe {
	int value = 0;
	~TlsProbe() { dtor_runs++; }
};
static thread_local TlsProbe tls_probe;

static int
guarded_static()
{
	static int once = [] {
		std::this_thread::sleep_for(std::chrono::milliseconds(5));
		return 99;
	}();
	return once;
}

static void
test_threads()
{
	/* create + join, arguments passed by value and by reference */
	int result = 0;
	std::thread t1([&result](int a, int b) { result = a * b; }, 6, 7);
	t1.join();
	check(result == 42 && !t1.joinable(), "std::thread: create, pass arguments, join");

	/* a mutex and an atomic under real contention */
	const int nthreads = 4, iters = 2000;
	std::mutex mu;
	long guarded = 0;
	std::atomic<long> atomic_count{0};
	std::vector<std::thread> pool;
	for (int i = 0; i < nthreads; i++)
		pool.emplace_back([&] {
			for (int k = 0; k < iters; k++) {
				{
					std::lock_guard<std::mutex> lk(mu);
					guarded++;
				}
				atomic_count.fetch_add(1, std::memory_order_relaxed);
			}
		});
	for (auto &t : pool)
		t.join();
	check(guarded == (long)nthreads * iters && atomic_count == (long)nthreads * iters,
	    "std::mutex + std::atomic: 4 threads x 2000 increments, none lost");

	/* condition variable: a producer hands 5 items to a consumer */
	std::mutex qmu;
	std::condition_variable qcv;
	std::vector<int> queue;
	bool done = false;
	long consumed = 0;
	std::thread consumer([&] {
		std::unique_lock<std::mutex> lk(qmu);
		for (;;) {
			qcv.wait(lk, [&] { return !queue.empty() || done; });
			while (!queue.empty()) {
				consumed += queue.back();
				queue.pop_back();
			}
			if (done)
				break;
		}
	});
	for (int i = 1; i <= 5; i++) {
		{
			std::lock_guard<std::mutex> lk(qmu);
			queue.push_back(i);
		}
		qcv.notify_one();
	}
	{
		std::lock_guard<std::mutex> lk(qmu);
		done = true;
	}
	qcv.notify_one();
	consumer.join();
	check(consumed == 15, "std::condition_variable: producer / consumer");

	/* thread_local: one copy per thread, destructors run when a thread ends */
	tls_probe.value = 1;
	std::atomic<int> distinct{0};
	std::vector<std::thread> tl;
	for (int i = 0; i < 3; i++)
		tl.emplace_back([&distinct, i] {
			tls_probe.value = 100 + i;
			std::this_thread::sleep_for(std::chrono::milliseconds(5));
			if (tls_probe.value == 100 + i)
				distinct++;
		});
	for (auto &t : tl)
		t.join();
	check(distinct == 3 && tls_probe.value == 1,
	    "thread_local: a private copy per thread, the main thread's untouched");
	check(dtor_runs == 3, "thread_local: destructors ran as the three threads exited");

	/* call_once and a function-local static initialised under contention */
	std::once_flag flag;
	std::atomic<int> once_runs{0};
	std::atomic<int> seen99{0};
	std::vector<std::thread> racers;
	for (int i = 0; i < 4; i++)
		racers.emplace_back([&] {
			std::call_once(flag, [&] { once_runs++; });
			if (guarded_static() == 99)
				seen99++;
		});
	for (auto &t : racers)
		t.join();
	check(once_runs == 1 && seen99 == 4,
	    "std::call_once + thread-safe local static: initialised once, seen by all");

	/* exceptions thrown and caught in several threads at once, and one
	 * carried to the joining thread through a future */
	std::atomic<int> caught{0};
	std::vector<std::thread> thr;
	for (int i = 0; i < 4; i++)
		thr.emplace_back([&caught, i] {
			for (int k = 0; k < 50; k++) {
				try {
					thrower(2);
				} catch (const MyError &e) {
					if (e.code == 7)
						caught++;
				}
			}
			(void)i;
		});
	for (auto &t : thr)
		t.join();
	check(caught == 200, "exceptions in threads: 4 x 50 throw / catch, per-thread state intact");

	std::future<int> fut = std::async(std::launch::async, []() -> int {
		throw MyError("from async", 11);
	});
	int got = 0;
	try {
		fut.get();
	} catch (const MyError &e) {
		got = e.code;
	}
	check(got == 11, "std::async: an exception crosses the thread boundary through the future");

	std::future<int> fut2 = std::async(std::launch::async, [] { return 6 * 7; });
	check(fut2.get() == 42, "std::async: a value comes back through the future");

	/* time: steady_clock moves, sleep_for sleeps */
	auto t0 = std::chrono::steady_clock::now();
	std::this_thread::sleep_for(std::chrono::milliseconds(30));
	auto dt = std::chrono::duration_cast<std::chrono::milliseconds>(
	    std::chrono::steady_clock::now() - t0).count();
	check(dt >= 25 && dt < 2000, "std::chrono: steady_clock + sleep_for(30 ms)");

	check(std::this_thread::get_id() != std::thread::id(), "std::this_thread::get_id");
}

int
main()
{
	std::cout << "cxxtest: C++ on PrismOS (libstdc++ over mlibc, shared libgcc)\n";
	test_exceptions();
	test_streams();
	test_threads();
	std::cout << "cxxtest: " << passed << '/' << total << " checks passed\n";
	std::cout.flush();
	return passed == total ? 0 : 1;
}
