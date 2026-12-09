// Phase 5.2 proof: compiled ON PrismOS by the native g++.
#include <iostream>
#include <string>

int main()
{
	std::string who = "g++";
	try {
		throw 42;
	} catch (int e) {
		std::cout << "native " << who << " compiled this on PrismOS (caught "
			  << e << ")" << std::endl;
	}
	return 0;
}
