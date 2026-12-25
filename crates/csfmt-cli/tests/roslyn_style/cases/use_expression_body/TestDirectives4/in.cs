#define DEBUG
using System;

class Program
{
    void Method()
    {
        void Bar()
        {
#if DEBUG
            Console.WriteLine(0);
#elif RELEASE
            Console.WriteLine(1);
#else
            Console.WriteLine(2);
#endif
        }
    }
}